//! ARMv8-A Stage-1 translation for a bounded AArch64 guest machine.
//!
//! This implementation currently supports 4 KiB translation granules and
//! 4-level/3-level/2-level/1-level walks, block descriptors at L1/L2, and
//! page descriptors at L3. It deliberately rejects unsupported TCR modes
//! instead of silently applying an incorrect translation.

use crate::guest_bus::{GuestBusError, GuestSystemBus};
use std::collections::HashMap;

const SCTLR_M: u64 = 1;
const TCR_T0SZ_MASK: u64 = 0x3f;
const TCR_EPD0: u64 = 1 << 7;
const TCR_TG0_MASK: u64 = 0b11 << 14;
const TCR_T1SZ_MASK: u64 = 0x3f << 16;
const TCR_EPD1: u64 = 1 << 23;
const TCR_TG1_MASK: u64 = 0b11 << 30;
const TCR_A1: u64 = 1 << 22;
const TCR_AS: u64 = 1 << 36;
const TCR_IPS_MASK: u64 = 0b111 << 32;
const TCR_TBI0: u64 = 1 << 37;
const TCR_TBI1: u64 = 1 << 38;
const TCR_HA: u64 = 1 << 39;
const TCR_HD: u64 = 1 << 40;
const TCR_DS: u64 = 1 << 59;
const SCTLR_WXN: u64 = 1 << 19;
const SCTLR_E0E: u64 = 1 << 24;
const SCTLR_EE: u64 = 1 << 25;
const DESC_VALID: u64 = 1;
const DESC_TYPE: u64 = 2;
const DESC_ATTR_INDEX_MASK: u64 = 0b111 << 2;
const DESC_AP_MASK: u64 = 0b11 << 6;
const DESC_AF: u64 = 1 << 10;
const DESC_PXN: u64 = 1 << 53;
const DESC_UXN: u64 = 1 << 54;
const DESC_AP_TABLE_NO_EL0: u64 = 1 << 62;
const DESC_AP_TABLE_RO: u64 = 1 << 61;
const DESC_UXN_TABLE: u64 = 1 << 60;
const DESC_PXN_TABLE: u64 = 1 << 59;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MmuAccess {
    Read,
    Write,
    Execute,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MmuPrivilege {
    El0,
    El1,
    /// EL1 data access while PSTATE.PAN is set. Instruction fetch remains
    /// governed by the normal privileged execute permission.
    El1Pan,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranslationFaultKind {
    AddressSize,
    Translation,
    AccessFlag,
    Permission,
    Alignment,
    ExternalAbort,
    UnsupportedConfiguration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TranslationFault {
    pub kind: TranslationFaultKind,
    pub level: u8,
    pub virtual_address: u64,
    pub access: MmuAccess,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TranslationRegisters {
    pub sctlr_el1: u64,
    pub tcr_el1: u64,
    pub ttbr0_el1: u64,
    pub ttbr1_el1: u64,
    pub mair_el1: u64,
}

impl TranslationRegisters {
    pub fn from_sysregs(sysregs: &std::collections::HashMap<u16, u64>) -> Self {
        Self {
            sctlr_el1: *sysregs.get(&0xC080).unwrap_or(&0),
            tcr_el1: *sysregs.get(&0xC102).unwrap_or(&0),
            ttbr0_el1: *sysregs.get(&0xC100).unwrap_or(&0),
            ttbr1_el1: *sysregs.get(&0xC101).unwrap_or(&0),
            mair_el1: *sysregs.get(&0xC510).unwrap_or(&0),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct TlbEntry {
    output_base: u64,
    page_shift: u8,
    read_el0: bool,
    write_el0: bool,
    execute_el0: bool,
    read_el1: bool,
    write_el1: bool,
    execute_el1: bool,
    attr_index: u8,
    asid: u16,
    upper: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct TlbKey {
    virtual_page_4k: u64,
    asid: u16,
    upper: bool,
}

#[derive(Debug, Default)]
pub struct Arm64Stage1Mmu {
    tlb: HashMap<TlbKey, TlbEntry>,
    pub walks: u64,
    pub hits: u64,
    pub invalidations: u64,
}

#[derive(Debug, Clone, Copy)]
struct WalkConfig {
    ttbr: u64,
    va_bits: u8,
    start_level: u8,
    pa_bits: u8,
    asid: u16,
    upper: bool,
}

impl Arm64Stage1Mmu {
    pub fn new() -> Self { Self::default() }

    pub fn invalidate_all(&mut self) {
        self.tlb.clear();
        self.invalidations = self.invalidations.wrapping_add(1);
    }

    pub fn invalidate_asid(&mut self, asid: u16) {
        self.tlb.retain(|key, _| key.asid != asid);
        self.invalidations = self.invalidations.wrapping_add(1);
    }

    pub fn invalidate_va(&mut self, virtual_address: u64, asid: u16) {
        self.tlb.retain(|key, entry| {
            !(key.asid == asid
                && (virtual_address >> entry.page_shift)
                    == (key.virtual_page_4k >> (entry.page_shift - 12)))
        });
        self.invalidations = self.invalidations.wrapping_add(1);
    }

    pub fn translate(
        &mut self,
        bus: &GuestSystemBus,
        regs: TranslationRegisters,
        virtual_address: u64,
        access: MmuAccess,
        privilege: MmuPrivilege,
    ) -> Result<u64, TranslationFault> {
        if regs.sctlr_el1 & SCTLR_M == 0 {
            return Ok(virtual_address);
        }
        // This machine is little-endian only. Do not silently reinterpret
        // instruction/data bytes when the guest enables either EL0 or EL1
        // big-endian data accesses.
        if regs.sctlr_el1 & (SCTLR_E0E | SCTLR_EE) != 0 {
            return Err(fault(TranslationFaultKind::UnsupportedConfiguration, 0, virtual_address, access));
        }
        let config = select_walk_config(regs, virtual_address, access)?;
        if !canonical_address(virtual_address, config.va_bits, config.upper) {
            return Err(fault(TranslationFaultKind::AddressSize, 0, virtual_address, access));
        }
        let key = TlbKey {
            virtual_page_4k: virtual_address >> 12,
            asid: config.asid,
            upper: config.upper,
        };
        if let Some(entry) = self.tlb.get(&key).copied() {
            if permission_allows(entry, access, privilege) {
                self.hits = self.hits.wrapping_add(1);
                let offset_mask = (1u64 << entry.page_shift) - 1;
                return Ok(entry.output_base | (virtual_address & offset_mask));
            }
            return Err(fault(TranslationFaultKind::Permission, 3, virtual_address, access));
        }
        self.walks = self.walks.wrapping_add(1);
        let entry = walk_page_tables(bus, config, regs.sctlr_el1, regs.mair_el1, virtual_address, access)?;
        if !permission_allows(entry, access, privilege) {
            return Err(fault(TranslationFaultKind::Permission, 3, virtual_address, access));
        }
        self.tlb.insert(key, entry);
        let offset_mask = (1u64 << entry.page_shift) - 1;
        Ok(entry.output_base | (virtual_address & offset_mask))
    }
}

fn select_walk_config(
    regs: TranslationRegisters,
    va: u64,
    access: MmuAccess,
) -> Result<WalkConfig, TranslationFault> {
    let upper = (va >> 63) != 0;
    let (t0sz, tg, epd, ttbr) = if upper {
        (
            ((regs.tcr_el1 & TCR_T1SZ_MASK) >> 16) as u8,
            ((regs.tcr_el1 & TCR_TG1_MASK) >> 30) as u8,
            regs.tcr_el1 & TCR_EPD1 != 0,
            regs.ttbr1_el1,
        )
    } else {
        (
            (regs.tcr_el1 & TCR_T0SZ_MASK) as u8,
            ((regs.tcr_el1 & TCR_TG0_MASK) >> 14) as u8,
            regs.tcr_el1 & TCR_EPD0 != 0,
            regs.ttbr0_el1,
        )
    };
    if epd {
        // EPDn disables table walks for this address space and architecturally
        // produces a level-0 translation fault (rather than a host-side
        // unsupported-configuration error).
        return Err(fault(TranslationFaultKind::Translation, 0, va, access));
    }
    if (if upper { regs.tcr_el1 & TCR_TBI1 } else { regs.tcr_el1 & TCR_TBI0 }) != 0
        || regs.tcr_el1 & (TCR_HA | TCR_HD | TCR_DS) != 0
    {
        // Hardware access/dirty updates, top-byte-ignore and LPA2 are not
        // implemented by this 4 KiB / <=48-bit software walker.
        return Err(fault(TranslationFaultKind::UnsupportedConfiguration, 0, va, access));
    }
    // TG0=00 and TG1=10 encode 4 KiB. Other granules must not be
    // interpreted with 4 KiB index arithmetic.
    if (!upper && tg != 0) || (upper && tg != 2) {
        return Err(fault(TranslationFaultKind::UnsupportedConfiguration, 0, va, access));
    }
    let va_bits = 64u8.saturating_sub(t0sz);
    if !(16..=48).contains(&va_bits) {
        return Err(fault(TranslationFaultKind::UnsupportedConfiguration, 0, va, access));
    }
    let start_level = if va_bits > 39 { 0 } else if va_bits > 30 { 1 } else if va_bits > 21 { 2 } else { 3 };
    let ips = ((regs.tcr_el1 & TCR_IPS_MASK) >> 32) as u8;
    let pa_bits = match ips {
        0 => 32,
        1 => 36,
        2 => 40,
        3 => 42,
        4 => 44,
        5 => 48,
        // 52-bit output addresses with a 4 KiB granule require LPA2 (TCR.DS)
        // and its extended descriptor/TTBR encoding, which is not implemented.
        _ => return Err(fault(TranslationFaultKind::UnsupportedConfiguration, 0, va, access)),
    };
    // TCR.A1 selects which TTBR contributes the ASID for both address spaces.
    let asid_source = if regs.tcr_el1 & TCR_A1 != 0 { regs.ttbr1_el1 } else { regs.ttbr0_el1 };
    let asid = if regs.tcr_el1 & TCR_AS != 0 {
        (asid_source >> 48) as u16
    } else {
        ((asid_source >> 48) as u8) as u16
    };
    Ok(WalkConfig { ttbr, va_bits, start_level, pa_bits, asid, upper })
}

fn canonical_address(va: u64, bits: u8, upper: bool) -> bool {
    if bits >= 64 { return true; }
    let upper_bits = va >> bits;
    if upper {
        upper_bits == ((1u64 << (64 - bits)) - 1)
    } else {
        upper_bits == 0
    }
}

fn walk_page_tables(
    bus: &GuestSystemBus,
    config: WalkConfig,
    sctlr: u64,
    mair: u64,
    va: u64,
    access: MmuAccess,
) -> Result<TlbEntry, TranslationFault> {
    let pa_mask = ((1u64 << config.pa_bits.min(52)) - 1) & !0xFFF;
    let ttbr_address_field = config.ttbr & (((1u64 << 52) - 1) & !0xFFF);
    if ttbr_address_field & !pa_mask != 0 {
        return Err(fault(TranslationFaultKind::AddressSize, config.start_level, va, access));
    }
    let mut table = config.ttbr & pa_mask;
    if table & 0xFFF != 0 {
        return Err(fault(TranslationFaultKind::AddressSize, config.start_level, va, access));
    }
    let mut table_no_el0 = false;
    let mut table_ro = false;
    let mut table_pxn = false;
    let mut table_uxn = false;

    for level in config.start_level..=3 {
        let shift = 12 + 9 * (3 - level);
        let index = (va >> shift) & 0x1FF;
        let descriptor_address = table.checked_add(index * 8)
            .ok_or_else(|| fault(TranslationFaultKind::AddressSize, level, va, access))?;
        let descriptor = bus.read_guest_ram_u64(descriptor_address)
            .map_err(|_| fault(TranslationFaultKind::ExternalAbort, level, va, access))?;
        if descriptor & DESC_VALID == 0 {
            return Err(fault(TranslationFaultKind::Translation, level, va, access));
        }
        let is_table = level < 3 && descriptor & DESC_TYPE == DESC_TYPE;
        let is_block = level < 3 && descriptor & DESC_TYPE == 0;
        let is_page = level == 3 && descriptor & DESC_TYPE == DESC_TYPE;
        if is_table {
            let table_address_field = descriptor & (((1u64 << 52) - 1) & !0xFFF);
            if table_address_field & !pa_mask != 0 {
                return Err(fault(TranslationFaultKind::AddressSize, level, va, access));
            }
            table_no_el0 |= descriptor & DESC_AP_TABLE_NO_EL0 != 0;
            table_ro |= descriptor & DESC_AP_TABLE_RO != 0;
            table_pxn |= descriptor & DESC_PXN_TABLE != 0;
            table_uxn |= descriptor & DESC_UXN_TABLE != 0;
            table = descriptor & pa_mask;
            continue;
        }
        if !is_block && !is_page {
            return Err(fault(TranslationFaultKind::Translation, level, va, access));
        }
        if level == 0 && is_block {
            return Err(fault(TranslationFaultKind::Translation, level, va, access));
        }
        if descriptor & DESC_AF == 0 {
            return Err(fault(TranslationFaultKind::AccessFlag, level, va, access));
        }
        let page_shift = shift as u8;
        let page_mask = (1u64 << page_shift) - 1;
        let output_address = descriptor & (((1u64 << 52) - 1) & !0xFFF);
        if output_address & !pa_mask != 0 {
            return Err(fault(TranslationFaultKind::AddressSize, level, va, access));
        }
        // Block descriptors must be aligned to the block size. Do not silently
        // discard reserved low address bits when forming the output address.
        if output_address & page_mask != 0 {
            return Err(fault(TranslationFaultKind::AddressSize, level, va, access));
        }
        let output_base = descriptor & pa_mask & !page_mask;
        let ap = ((descriptor & DESC_AP_MASK) >> 6) as u8;
        let el0_access = ap & 1 != 0 && !table_no_el0;
        let read_only = ap & 2 != 0 || table_ro;
        let pxn = descriptor & DESC_PXN != 0 || table_pxn;
        let uxn = descriptor & DESC_UXN != 0 || table_uxn;
        let writable_el1 = !read_only;
        let wxn = sctlr & SCTLR_WXN != 0;
        let attr_index = ((descriptor & DESC_ATTR_INDEX_MASK) >> 2) as u8;
        let mair_attr = ((mair >> (u32::from(attr_index) * 8)) & 0xFF) as u8;
        // MAIR Device encodings occupy 0x00..0x0F. Device mappings are never
        // executable; normal-memory attributes (for example 0x44/0xFF) retain
        // the descriptor's PXN/UXN and SCTLR.WXN permissions.
        let device_memory = mair_attr & 0xF0 == 0;
        return Ok(TlbEntry {
            output_base,
            page_shift,
            read_el0: el0_access,
            write_el0: el0_access && !read_only,
            execute_el0: el0_access && !uxn && !device_memory,
            read_el1: true,
            write_el1: !read_only,
            execute_el1: !device_memory && !pxn && !(wxn && writable_el1),
            attr_index,
            asid: config.asid,
            upper: config.upper,
        });
    }
    Err(fault(TranslationFaultKind::Translation, 3, va, access))
}

fn permission_allows(entry: TlbEntry, access: MmuAccess, privilege: MmuPrivilege) -> bool {
    match (privilege, access) {
        (MmuPrivilege::El0, MmuAccess::Read) => entry.read_el0,
        (MmuPrivilege::El0, MmuAccess::Write) => entry.write_el0,
        (MmuPrivilege::El0, MmuAccess::Execute) => entry.execute_el0,
        (MmuPrivilege::El1, MmuAccess::Read) => entry.read_el1,
        (MmuPrivilege::El1, MmuAccess::Write) => entry.write_el1,
        (MmuPrivilege::El1, MmuAccess::Execute) => entry.execute_el1,
        (MmuPrivilege::El1Pan, MmuAccess::Read) => entry.read_el1 && !entry.read_el0,
        (MmuPrivilege::El1Pan, MmuAccess::Write) => entry.write_el1 && !entry.read_el0,
        (MmuPrivilege::El1Pan, MmuAccess::Execute) => entry.execute_el1,
    }
}

fn fault(kind: TranslationFaultKind, level: u8, virtual_address: u64, access: MmuAccess) -> TranslationFault {
    TranslationFault { kind, level, virtual_address, access }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::guest_bus::{GuestPciRootComplex, GuestSystemBus};
    use crate::guest_memory::GuestRam;
    use std::sync::Arc;

    fn bus_with_tables() -> (GuestSystemBus, TranslationRegisters) {
        // RAM uses a physical base that does not overlap the ECAM/BAR apertures.
        let ram = Arc::new(GuestRam::new(0x4000_0000, 0x20_000).unwrap());
        let disk = Arc::new(TestDisk);
        let nvme = crate::nvme::NvmeController::new(ram.clone(), disk, None);
        let pci = crate::pci_nvme::PciNvmeFunction::new(nvme);
        let bus = GuestSystemBus::new(ram.clone(), GuestPciRootComplex::new(pci)).unwrap();
        // L0 -> L1 -> L2 -> L3; map VA 0x4000_0000 to PA 0x4000_8000.
        ram.write_bytes(0x4000_0000, &(0x4000_1000u64 | 3).to_le_bytes()).unwrap();
        ram.write_bytes(0x4000_1008, &(0x4000_2000u64 | 3).to_le_bytes()).unwrap(); // L1 index 1
        ram.write_bytes(0x4000_2000, &(0x4000_3000u64 | 3).to_le_bytes()).unwrap();
        let page_desc = 0x4000_8000u64 | 3 | (1 << 10); // AF=1, AP=00, EL1 RW + executable
        ram.write_bytes(0x4000_3000, &page_desc.to_le_bytes()).unwrap();
        let regs = TranslationRegisters {
            sctlr_el1: 1,
            tcr_el1: 16 | (5 << 32), // 48-bit VA, TG0=4K, IPS=48-bit
            ttbr0_el1: 0x4000_0000,
            ttbr1_el1: 0,
            mair_el1: 0xFF,
        };
        (bus, regs)
    }

    struct TestDisk;
    impl crate::block_device::BlockDevice for TestDisk {
        fn geometry(&self) -> crate::block_device::BlockGeometry { crate::block_device::BlockGeometry { capacity_bytes: 4096, sector_size: 512, sector_count: 8, writable: false } }
        fn read_sectors(&self, _lba: u64, out: &mut [u8]) -> Result<(), crate::block_device::BlockError> { out.fill(0); Ok(()) }
        fn write_sectors(&self, _lba: u64, _input: &[u8]) -> Result<(), crate::block_device::BlockError> { Err(crate::block_device::BlockError::ReadOnly) }
        fn flush(&self) -> Result<(), crate::block_device::BlockError> { Ok(()) }
    }

    #[test]
    fn translation_table_walks_must_read_normal_guest_ram_not_mmio() {
        let (bus, mut regs) = bus_with_tables();
        regs.ttbr0_el1 = crate::guest_bus::GUEST_ECAM_BASE;
        let mut mmu = Arm64Stage1Mmu::new();
        let fault = mmu.translate(&bus, regs, 0x4000_0000, MmuAccess::Read, MmuPrivilege::El1).unwrap_err();
        assert_eq!(fault.kind, TranslationFaultKind::ExternalAbort);
        assert_eq!(fault.level, 0);
    }

    #[test]
    fn walks_four_level_4k_tables_and_preserves_page_offset() {
        let (bus, regs) = bus_with_tables();
        let mut mmu = Arm64Stage1Mmu::new();
        assert_eq!(mmu.translate(&bus, regs, 0x4000_0123, MmuAccess::Read, MmuPrivilege::El1), Ok(0x4000_8123));
        assert_eq!(mmu.walks, 1);
        assert_eq!(mmu.translate(&bus, regs, 0x4000_0ABC, MmuAccess::Read, MmuPrivilege::El1), Ok(0x4000_8ABC));
        assert_eq!(mmu.hits, 1);
    }



    #[test]
    fn epd0_disables_walk_and_returns_level_zero_translation_fault() {
        let (bus, mut regs) = bus_with_tables();
        regs.tcr_el1 |= TCR_EPD0;
        let mut mmu = Arm64Stage1Mmu::new();
        let fault = mmu.translate(&bus, regs, 0x4000_0000, MmuAccess::Read, MmuPrivilege::El1).unwrap_err();
        assert_eq!(fault.kind, TranslationFaultKind::Translation);
        assert_eq!(fault.level, 0);
        assert_eq!(mmu.walks, 0);
    }

    #[test]
    fn tcr_a1_and_asid_size_control_tlb_tag_selection() {
        let (bus, mut regs) = bus_with_tables();
        regs.ttbr0_el1 |= (0x12u64) << 48;
        regs.ttbr1_el1 |= (0x34u64) << 48;
        let mut mmu = Arm64Stage1Mmu::new();
        // With A1=0, lower VA uses TTBR0 ASID.
        assert!(mmu.translate(&bus, regs, 0x4000_0000, MmuAccess::Read, MmuPrivilege::El1).is_ok());
        assert!(mmu.tlb.keys().any(|key| key.asid == 0x12));
        mmu.invalidate_all();
        regs.tcr_el1 |= TCR_A1;
        assert!(mmu.translate(&bus, regs, 0x4000_0000, MmuAccess::Read, MmuPrivilege::El1).is_ok());
        assert!(mmu.tlb.keys().any(|key| key.asid == 0x34));
        mmu.invalidate_all();
        regs.tcr_el1 &= !TCR_A1;
        regs.tcr_el1 |= TCR_AS;
        regs.ttbr0_el1 = (regs.ttbr0_el1 & !(0xFFFFu64 << 48)) | (0xABCDu64 << 48);
        assert!(mmu.translate(&bus, regs, 0x4000_0000, MmuAccess::Read, MmuPrivilege::El1).is_ok());
        assert!(mmu.tlb.keys().any(|key| key.asid == 0xABCD));
    }

    #[test]
    fn rejects_block_descriptor_with_misaligned_output_address() {
        let (bus, _regs) = bus_with_tables();
        let ram = bus.ram();
        // Replace L1 entry with a block descriptor containing a reserved low
        // output-address bit. L1 blocks are 1 GiB aligned.
        ram.write_bytes(0x4000_1008, &(0x4000_0000u64 | 1 | (1 << 10) | (1 << 21)).to_le_bytes()).unwrap();
        let regs = TranslationRegisters {
            sctlr_el1: 1,
            tcr_el1: 16 | (5 << 32),
            ttbr0_el1: 0x4000_0000,
            ..TranslationRegisters::default()
        };
        let mut mmu = Arm64Stage1Mmu::new();
        assert_eq!(mmu.translate(&bus, regs, 0x4000_0000, MmuAccess::Read, MmuPrivilege::El1).unwrap_err().kind,
            TranslationFaultKind::AddressSize);
    }

    #[test]
    fn sctlr_wxn_blocks_el1_execution_of_writable_mapping() {
        let (bus, mut regs) = bus_with_tables();
        regs.sctlr_el1 |= SCTLR_WXN;
        let mut mmu = Arm64Stage1Mmu::new();
        assert_eq!(
            mmu.translate(&bus, regs, 0x4000_0000, MmuAccess::Execute, MmuPrivilege::El1),
            Err(fault(TranslationFaultKind::Permission, 3, 0x4000_0000, MmuAccess::Execute))
        );
        assert_eq!(
            mmu.translate(&bus, regs, 0x4000_0000, MmuAccess::Execute, MmuPrivilege::El0),
            Err(fault(TranslationFaultKind::Permission, 3, 0x4000_0000, MmuAccess::Execute))
        );
    }

    #[test]
    fn mair_device_mapping_is_never_executable_but_remains_data_accessible() {
        let (bus, _regs) = bus_with_tables();
        let regs = TranslationRegisters {
            sctlr_el1: SCTLR_M,
            tcr_el1: 16 | (5 << 32),
            ttbr0_el1: 0x4000_0000,
            mair_el1: 0x00, // AttrIdx 0 = Device-nGnRnE.
            ..TranslationRegisters::default()
        };
        let mut mmu = Arm64Stage1Mmu::new();
        assert_eq!(mmu.translate(&bus, regs, 0x4000_0000, MmuAccess::Read, MmuPrivilege::El1), Ok(0x4000_8000));
        assert_eq!(mmu.translate(&bus, regs, 0x4000_0000, MmuAccess::Write, MmuPrivilege::El1), Ok(0x4000_8000));
        assert_eq!(mmu.translate(&bus, regs, 0x4000_0000, MmuAccess::Execute, MmuPrivilege::El1),
            Err(fault(TranslationFaultKind::Permission, 3, 0x4000_0000, MmuAccess::Execute)));
    }

    #[test]
    fn big_endian_sctlr_modes_are_rejected_instead_of_misinterpreting_bytes() {
        let (bus, mut regs) = bus_with_tables();
        let mut mmu = Arm64Stage1Mmu::new();
        regs.sctlr_el1 |= SCTLR_EE;
        assert_eq!(mmu.translate(&bus, regs, 0x4000_0000, MmuAccess::Read, MmuPrivilege::El1).unwrap_err().kind,
            TranslationFaultKind::UnsupportedConfiguration);
        regs.sctlr_el1 &= !SCTLR_EE;
        regs.sctlr_el1 |= SCTLR_E0E;
        assert_eq!(mmu.translate(&bus, regs, 0x4000_0000, MmuAccess::Read, MmuPrivilege::El0).unwrap_err().kind,
            TranslationFaultKind::UnsupportedConfiguration);
    }

    #[test]
    fn pan_blocks_el1_data_access_to_el0_accessible_page_but_not_execute() {
        let (bus, _regs) = bus_with_tables();
        let ram = bus.ram();
        // AP[1:0] = 01: EL0 and EL1 read/write.
        let descriptor = 0x4000_8000u64 | 3 | (1 << 10) | (1 << 6);
        ram.write_bytes(0x4000_3000, &descriptor.to_le_bytes()).unwrap();
        let regs = TranslationRegisters {
            sctlr_el1: 1,
            tcr_el1: 16 | (5 << 32),
            ttbr0_el1: 0x4000_0000,
            mair_el1: 0xFF,
            ..TranslationRegisters::default()
        };
        let mut mmu = Arm64Stage1Mmu::new();
        assert!(mmu.translate(&bus, regs, 0x4000_0000, MmuAccess::Read, MmuPrivilege::El0).is_ok());
        assert_eq!(
            mmu.translate(&bus, regs, 0x4000_0000, MmuAccess::Read, MmuPrivilege::El1Pan),
            Err(fault(TranslationFaultKind::Permission, 3, 0x4000_0000, MmuAccess::Read))
        );
        assert!(mmu.translate(&bus, regs, 0x4000_0000, MmuAccess::Execute, MmuPrivilege::El1Pan).is_ok());
    }

    #[test]
    fn rejects_access_flag_hardware_update_and_lpa2_modes_instead_of_miswalking() {
        let (bus, mut regs) = bus_with_tables();
        let mut mmu = Arm64Stage1Mmu::new();
        regs.tcr_el1 |= TCR_HA;
        assert_eq!(mmu.translate(&bus, regs, 0x4000_0000, MmuAccess::Read, MmuPrivilege::El1).unwrap_err().kind,
            TranslationFaultKind::UnsupportedConfiguration);
        regs.tcr_el1 &= !TCR_HA;
        regs.tcr_el1 |= TCR_DS;
        assert_eq!(mmu.translate(&bus, regs, 0x4000_0000, MmuAccess::Read, MmuPrivilege::El1).unwrap_err().kind,
            TranslationFaultKind::UnsupportedConfiguration);
    }

    #[test]
    fn enforces_read_only_and_execute_never_permissions() {
        let (bus, mut regs) = bus_with_tables();
        let ram = bus.ram();
        let descriptor = 0x4000_8000u64 | 3 | (1 << 10) | (1 << 7) | (1 << 54);
        ram.write_bytes(0x4000_3000, &descriptor.to_le_bytes()).unwrap();
        let mut mmu = Arm64Stage1Mmu::new();
        assert_eq!(mmu.translate(&bus, regs, 0x4000_0000, MmuAccess::Write, MmuPrivilege::El1), Err(fault(TranslationFaultKind::Permission, 3, 0x4000_0000, MmuAccess::Write)));
        mmu.invalidate_all();
        assert_eq!(mmu.translate(&bus, regs, 0x4000_0000, MmuAccess::Execute, MmuPrivilege::El1), Ok(0x4000_8000)); // EL1 uses PXN, not UXN
        regs.tcr_el1 |= TCR_TBI0;
        mmu.invalidate_all();
        assert_eq!(mmu.translate(&bus, regs, 0x4000_0000, MmuAccess::Read, MmuPrivilege::El1).unwrap_err().kind, TranslationFaultKind::UnsupportedConfiguration);
    }
}
