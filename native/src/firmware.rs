//! Early ARM64 platform description and ACPI table installer.
//!
//! This module builds a bounded ACPI 6.5 discovery set (RSDP, XSDT, FADT,
//! DSDT, MADT, GTDT, MCFG and PPTT) for the current one-CPU / one-PCI-bus
//! machine. It is not a replacement for EDK2: EFI Boot/Runtime Services,
//! device protocols, Secure Boot and Windows boot hand-off remain separate.

use crate::guest_memory::{GuestRam, GuestRamError};
use crate::guest_bus::GUEST_ECAM_BASE;
use crate::gicv3::{GICD_BASE, GICR_BASE, GICR_SIZE};

pub const ACPI_20_TABLE_GUID: [u8; 16] = [
    0x71, 0xE8, 0x68, 0x88, 0xF1, 0xE4, 0xD3, 0x11,
    0xBC, 0x22, 0x00, 0x80, 0xC7, 0x3C, 0x88, 0x81,
];

pub const ACPI_TABLES_OFFSET: u64 = 0x1_0000;
pub const ACPI_TABLES_RESERVED_SIZE: u64 = 0x7000;
const TABLES_OFFSET: u64 = ACPI_TABLES_OFFSET;
const MADT_OFFSET: u64 = 0x0000;
const GTDT_OFFSET: u64 = 0x1000;
const MCFG_OFFSET: u64 = 0x2000;
const PPTT_OFFSET: u64 = 0x2800;
const FADT_OFFSET: u64 = 0x3000;
const DSDT_OFFSET: u64 = 0x4000;
const XSDT_OFFSET: u64 = 0x5000;
const RSDP_OFFSET: u64 = 0x6000;
const FADT_LENGTH: usize = 276;
const ACPI_OEM_ID: &[u8; 6] = b"JITARA";
const ACPI_OEM_TABLE_ID: &[u8; 8] = b"JITARAMV";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FirmwareError {
    GuestRam(GuestRamError),
    AddressOverflow,
    InsufficientGuestRam,
    InvalidPlatformConfiguration,
}

impl From<GuestRamError> for FirmwareError {
    fn from(value: GuestRamError) -> Self { Self::GuestRam(value) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AcpiPlatformConfig {
    pub processor_uid: u32,
    pub mpidr: u64,
    pub gicd_base: u64,
    pub gicr_base: u64,
    pub gicr_size: u32,
    pub ecam_base: u64,
    pub pci_start_bus: u8,
    pub pci_end_bus: u8,
    pub non_secure_el1_timer_gsiv: u32,
    pub virtual_el1_timer_gsiv: u32,
    /// PSCI conduit advertised through FADT ARM_BOOT_ARCH. false = SMC, true = HVC.
    pub psci_use_hvc: bool,
}

impl Default for AcpiPlatformConfig {
    fn default() -> Self {
        Self {
            processor_uid: 0,
            // MPIDR_EL1 RES1=1 and U=1; all affinity fields identify PE 0.
            mpidr: 0xC000_0000,
            gicd_base: GICD_BASE,
            gicr_base: GICR_BASE,
            gicr_size: GICR_SIZE as u32,
            ecam_base: GUEST_ECAM_BASE,
            pci_start_bus: 0,
            pci_end_bus: 0,
            // Architectural PPI assignments used by this single-CPU model.
            non_secure_el1_timer_gsiv: 30,
            virtual_el1_timer_gsiv: 27,
            psci_use_hvc: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AcpiTables {
    pub rsdp_gpa: u64,
    pub xsdt_gpa: u64,
    pub madt_gpa: u64,
    pub gtdt_gpa: u64,
    pub mcfg_gpa: u64,
    pub pptt_gpa: u64,
    pub fadt_gpa: u64,
    pub dsdt_gpa: u64,
    pub reserved_base: u64,
    pub reserved_size: u64,
    pub total_bytes: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(C)]
pub struct UefiConfigurationTableEntry {
    pub guid: [u8; 16],
    pub table_gpa: u64,
}

/// UEFI 2.x EFI_MEMORY_DESCRIPTOR wire layout (40 bytes on the supported
/// 64-bit ARM64 target). This serializes the platform's pre-boot map metadata;
/// an actual EFI_BOOT_SERVICES.GetMemoryMap implementation is still absent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(C)]
pub struct EfiMemoryDescriptor {
    pub memory_type: u32,
    pub padding: u32,
    pub physical_start: u64,
    pub virtual_start: u64,
    pub number_of_pages: u64,
    pub attributes: u64,
}

impl AcpiTables {
    /// The entry an eventual EFI System Table must publish for ACPI 2.0+.
    pub fn uefi_config_table_entry(self) -> UefiConfigurationTableEntry {
        UefiConfigurationTableEntry { guid: ACPI_20_TABLE_GUID, table_gpa: self.rsdp_gpa }
    }
}

/// UEFI-compatible memory type values used by the platform's pre-boot memory
/// layout. This is metadata for a future EFI_MEMORY_DESCRIPTOR array; it is
/// not itself an EFI System Table or Boot Services implementation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum UefiMemoryType {
    AcpiReclaimMemory = 9,
    MemoryMappedIo = 11,
    ConventionalMemory = 7,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FirmwareMemoryRegion {
    pub memory_type: UefiMemoryType,
    pub physical_start: u64,
    pub length: u64,
    pub attributes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FirmwareMemoryLayout {
    pub regions: Vec<FirmwareMemoryRegion>,
}

impl FirmwareMemoryLayout {
    /// Convert the validated, page-aligned platform regions into EFI memory
    /// descriptors. The caller can publish these through a future UEFI memory
    /// map service without re-deriving device/RAM boundaries.
    pub fn to_efi_memory_descriptors(&self) -> Result<Vec<EfiMemoryDescriptor>, FirmwareError> {
        if !self.validate() {
            return Err(FirmwareError::InvalidPlatformConfiguration);
        }
        let mut descriptors = Vec::with_capacity(self.regions.len());
        for region in &self.regions {
            if region.length % 0x1000 != 0 {
                return Err(FirmwareError::InvalidPlatformConfiguration);
            }
            descriptors.push(EfiMemoryDescriptor {
                memory_type: region.memory_type as u32,
                padding: 0,
                physical_start: region.physical_start,
                virtual_start: 0,
                number_of_pages: region.length / 0x1000,
                attributes: region.attributes,
            });
        }
        Ok(descriptors)
    }

    pub fn validate(&self) -> bool {
        let mut previous_end = None;
        for region in &self.regions {
            if region.length == 0 || region.physical_start & 0xFFF != 0 || region.length & 0xFFF != 0 {
                return false;
            }
            let Some(end) = region.physical_start.checked_add(region.length) else { return false; };
            if previous_end.is_some_and(|previous| region.physical_start < previous) {
                return false;
            }
            previous_end = Some(end);
        }
        true
    }
}

/// Build the memory classification that a future UEFI firmware layer can
/// publish. Guest RAM is split around the ACPI reclaim region; platform
/// apertures are MMIO/uncacheable. No EFI Boot Services are synthesized here.
pub fn build_firmware_memory_layout(
    ram_base: u64,
    ram_size: usize,
    tables: AcpiTables,
    config: AcpiPlatformConfig,
) -> Result<FirmwareMemoryLayout, FirmwareError> {
    validate_config(config)?;
    if ram_base & 0xFFF != 0 || ram_size == 0 || ram_size & 0xFFF != 0 {
        return Err(FirmwareError::InvalidPlatformConfiguration);
    }
    let ram_length = u64::try_from(ram_size).map_err(|_| FirmwareError::AddressOverflow)?;
    let ram_end = ram_base.checked_add(ram_length).ok_or(FirmwareError::AddressOverflow)?;
    let acpi_end = tables.reserved_base.checked_add(tables.reserved_size).ok_or(FirmwareError::AddressOverflow)?;
    if tables.reserved_base < ram_base || acpi_end > ram_end
        || tables.reserved_size == 0 || tables.reserved_base & 0xFFF != 0 || tables.reserved_size & 0xFFF != 0
    {
        return Err(FirmwareError::InvalidPlatformConfiguration);
    }

    const EFI_MEMORY_UC: u64 = 1;
    const EFI_MEMORY_WB: u64 = 1 << 3;
    let mut regions = Vec::with_capacity(7);
    if tables.reserved_base > ram_base {
        regions.push(FirmwareMemoryRegion {
            memory_type: UefiMemoryType::ConventionalMemory,
            physical_start: ram_base,
            length: tables.reserved_base - ram_base,
            attributes: EFI_MEMORY_WB,
        });
    }
    regions.push(FirmwareMemoryRegion {
        memory_type: UefiMemoryType::AcpiReclaimMemory,
        physical_start: tables.reserved_base,
        length: tables.reserved_size,
        attributes: EFI_MEMORY_WB,
    });
    if acpi_end < ram_end {
        regions.push(FirmwareMemoryRegion {
            memory_type: UefiMemoryType::ConventionalMemory,
            physical_start: acpi_end,
            length: ram_end - acpi_end,
            attributes: EFI_MEMORY_WB,
        });
    }
    let mmio = [
        (config.gicd_base, crate::gicv3::GICD_SIZE),
        (config.gicr_base, u64::from(config.gicr_size)),
        (config.ecam_base, (u64::from(config.pci_end_bus) - u64::from(config.pci_start_bus) + 1) * 0x10_0000),
        (crate::guest_bus::GUEST_NVME_BAR0_BASE, crate::pci_nvme::NVME_BAR0_SIZE),
        (crate::guest_bus::GUEST_VIRTIO_NET_BAR0_BASE, crate::virtio_net::VIRTIO_NET_BAR0_SIZE),
    ];
    for (base, length) in mmio {
        let end = base.checked_add(length).ok_or(FirmwareError::AddressOverflow)?;
        if base & 0xFFF != 0 || length == 0 || length & 0xFFF != 0
            || (base < ram_end && ram_base < end)
        {
            return Err(FirmwareError::InvalidPlatformConfiguration);
        }
        regions.push(FirmwareMemoryRegion {
            memory_type: UefiMemoryType::MemoryMappedIo,
            physical_start: base,
            length,
            attributes: EFI_MEMORY_UC,
        });
    }
    regions.sort_by_key(|region| region.physical_start);
    let layout = FirmwareMemoryLayout { regions };
    if !layout.validate() {
        return Err(FirmwareError::InvalidPlatformConfiguration);
    }
    Ok(layout)
}

pub fn install_acpi_tables(
    ram: &GuestRam,
    config: AcpiPlatformConfig,
) -> Result<AcpiTables, FirmwareError> {
    validate_config(config)?;
    // Reserve a bounded 64 KiB table window and reject undersized RAM before
    // writing any table, so a failed installation never leaves a partial set.
    const REQUIRED_WINDOW: usize = ACPI_TABLES_RESERVED_SIZE as usize;
    if ram.size() < TABLES_OFFSET as usize + REQUIRED_WINDOW {
        return Err(FirmwareError::InsufficientGuestRam);
    }
    let base = ram.base_gpa().checked_add(TABLES_OFFSET).ok_or(FirmwareError::AddressOverflow)?;
    let madt_gpa = base.checked_add(MADT_OFFSET).ok_or(FirmwareError::AddressOverflow)?;
    let gtdt_gpa = base.checked_add(GTDT_OFFSET).ok_or(FirmwareError::AddressOverflow)?;
    let mcfg_gpa = base.checked_add(MCFG_OFFSET).ok_or(FirmwareError::AddressOverflow)?;
    let pptt_gpa = base.checked_add(PPTT_OFFSET).ok_or(FirmwareError::AddressOverflow)?;
    let fadt_gpa = base.checked_add(FADT_OFFSET).ok_or(FirmwareError::AddressOverflow)?;
    let dsdt_gpa = base.checked_add(DSDT_OFFSET).ok_or(FirmwareError::AddressOverflow)?;
    let xsdt_gpa = base.checked_add(XSDT_OFFSET).ok_or(FirmwareError::AddressOverflow)?;
    let rsdp_gpa = base.checked_add(RSDP_OFFSET).ok_or(FirmwareError::AddressOverflow)?;

    let madt = build_madt(config);
    let gtdt = build_gtdt(config);
    let mcfg = build_mcfg(config);
    let pptt = build_pptt(config);
    let dsdt = build_dsdt(config);
    let fadt = build_fadt(config, dsdt_gpa);
    let xsdt = build_xsdt(&[fadt_gpa, madt_gpa, gtdt_gpa, mcfg_gpa, pptt_gpa]);
    let rsdp = build_rsdp(xsdt_gpa);

    for (address, bytes) in [
        (madt_gpa, madt.as_slice()),
        (gtdt_gpa, gtdt.as_slice()),
        (mcfg_gpa, mcfg.as_slice()),
        (pptt_gpa, pptt.as_slice()),
        (fadt_gpa, fadt.as_slice()),
        (dsdt_gpa, dsdt.as_slice()),
        (xsdt_gpa, xsdt.as_slice()),
        (rsdp_gpa, rsdp.as_slice()),
    ] {
        ram.write_bytes(address, bytes)?;
    }

    let total_bytes = madt.len() + gtdt.len() + mcfg.len() + pptt.len() + fadt.len() + dsdt.len() + xsdt.len() + rsdp.len();
    Ok(AcpiTables {
        rsdp_gpa, xsdt_gpa, madt_gpa, gtdt_gpa, mcfg_gpa, pptt_gpa, fadt_gpa, dsdt_gpa,
        reserved_base: base,
        reserved_size: ACPI_TABLES_RESERVED_SIZE,
        total_bytes,
    })
}

pub fn verify_acpi_checksum(bytes: &[u8]) -> bool {
    bytes.iter().fold(0u8, |sum, byte| sum.wrapping_add(*byte)) == 0
}

fn validate_config(config: AcpiPlatformConfig) -> Result<(), FirmwareError> {
    const GRANULE_64K: u64 = 0x1_0000;
    const ECAM_BUS_SIZE: u64 = 0x10_0000;
    if config.pci_start_bus > config.pci_end_bus
        || config.gicr_size == 0
        || config.gicr_size as u64 % GRANULE_64K != 0
        || config.gicd_base % GRANULE_64K != 0
        || config.gicr_base % GRANULE_64K != 0
        || config.ecam_base % ECAM_BUS_SIZE != 0
        || !(16..=31).contains(&config.non_secure_el1_timer_gsiv)
        || !(16..=31).contains(&config.virtual_el1_timer_gsiv)
        || config.non_secure_el1_timer_gsiv == config.virtual_el1_timer_gsiv
        // This firmware description is explicitly for one modeled PE.
        || config.mpidr != 0xC000_0000
    {
        return Err(FirmwareError::InvalidPlatformConfiguration);
    }
    let ecam_size = (u64::from(config.pci_end_bus) - u64::from(config.pci_start_bus) + 1)
        .checked_mul(ECAM_BUS_SIZE)
        .ok_or(FirmwareError::InvalidPlatformConfiguration)?;
    let ranges = [
        (config.gicd_base, crate::gicv3::GICD_SIZE),
        (config.gicr_base, u64::from(config.gicr_size)),
        (config.ecam_base, ecam_size),
    ];
    for (index, (base, size)) in ranges.iter().copied().enumerate() {
        let end = base.checked_add(size).ok_or(FirmwareError::InvalidPlatformConfiguration)?;
        for (other_base, other_size) in ranges.iter().copied().skip(index + 1) {
            let other_end = other_base.checked_add(other_size).ok_or(FirmwareError::InvalidPlatformConfiguration)?;
            if base < other_end && other_base < end {
                return Err(FirmwareError::InvalidPlatformConfiguration);
            }
        }
    }
    Ok(())
}

fn build_madt(config: AcpiPlatformConfig) -> Vec<u8> {
    // Fixed MADT body: Local Interrupt Controller Address (8) + Flags (4).
    let mut body = vec![0u8; 12];

    // GICC, ACPI 6.5 Table 5.36: 82 bytes. GICR structure below describes
    // redistributors, therefore GICC.GICR Base Address is zero.
    let mut gicc = vec![0u8; 82];
    gicc[0] = 0x0B;
    gicc[1] = 82;
    put_u32(&mut gicc, 4, 0); // CPU interface number; GICv3 system-register interface.
    put_u32(&mut gicc, 8, config.processor_uid);
    put_u32(&mut gicc, 12, 1); // Enabled.
    put_u32(&mut gicc, 16, 0); // No ARM parking protocol; PSCI path is expected in a full platform.
    put_u32(&mut gicc, 20, 0); // PMU interrupt not exposed.
    put_u64(&mut gicc, 24, 0); // Parked address.
    put_u64(&mut gicc, 32, 0); // GICv2 CPU interface not present.
    put_u64(&mut gicc, 40, 0); // GICV.
    put_u64(&mut gicc, 48, 0); // GICH.
    put_u32(&mut gicc, 56, 0); // GIC maintenance interrupt not present.
    put_u64(&mut gicc, 60, 0); // GICR is described by a separate GICR entry.
    put_u64(&mut gicc, 68, config.mpidr);
    gicc[76] = 0; // Processor power efficiency class.
    gicc[78..80].copy_from_slice(&0u16.to_le_bytes()); // SPE overflow GSIV.
    gicc[80..82].copy_from_slice(&0u16.to_le_bytes()); // TRBE GSIV (ACPI 6.5).
    body.extend_from_slice(&gicc);

    // GICD, ACPI 6.5 Table 5.38: 24 bytes, GICv3.
    let mut gicd = vec![0u8; 24];
    gicd[0] = 0x0C;
    gicd[1] = 24;
    put_u32(&mut gicd, 4, 0);
    put_u64(&mut gicd, 8, config.gicd_base);
    put_u32(&mut gicd, 16, 0); // Reserved System Vector Base.
    gicd[20] = 3; // GICv3.
    body.extend_from_slice(&gicd);

    // GICR, ACPI 6.5 Table 5.41: 16 bytes.
    let mut gicr = vec![0u8; 16];
    gicr[0] = 0x0E;
    gicr[1] = 16;
    put_u64(&mut gicr, 4, config.gicr_base);
    put_u32(&mut gicr, 12, config.gicr_size);
    body.extend_from_slice(&gicr);

    build_sdt(*b"APIC", 5, &body)
}

fn build_gtdt(config: AcpiPlatformConfig) -> Vec<u8> {
    // ACPI 6.5 Table 5.117 fixed GTDT length is 104 bytes (revision 3).
    let mut body = vec![0u8; 68];
    put_u64(&mut body, 0, 0); // No memory-mapped counter-control block is exposed.
    put_u32(&mut body, 8, 0); // Reserved.
    put_u32(&mut body, 12, 0); // Secure EL1 timer omitted for non-secure guest.
    put_u32(&mut body, 16, 0);
    put_u32(&mut body, 20, config.non_secure_el1_timer_gsiv);
    put_u32(&mut body, 24, 0); // Level-triggered, active-high, not declared always-on.
    put_u32(&mut body, 28, config.virtual_el1_timer_gsiv);
    put_u32(&mut body, 32, 0);
    put_u32(&mut body, 36, 0); // EL2 timer absent.
    put_u32(&mut body, 40, 0);
    put_u64(&mut body, 44, 0); // No separate virtual EL2 counter-read block.
    put_u32(&mut body, 52, 0); // No platform timer descriptors.
    put_u32(&mut body, 56, 0);
    put_u32(&mut body, 60, 0); // VHE/virtual EL2 timer absent.
    put_u32(&mut body, 64, 0);
    build_sdt(*b"GTDT", 3, &body)
}

fn build_mcfg(config: AcpiPlatformConfig) -> Vec<u8> {
    // MCFG fixed reserved area (8) followed by one 16-byte allocation structure.
    let mut body = vec![0u8; 24];
    put_u64(&mut body, 8, config.ecam_base);
    put_u16(&mut body, 16, 0); // PCI segment group 0.
    body[18] = config.pci_start_bus;
    body[19] = config.pci_end_bus;
    put_u32(&mut body, 20, 0);
    build_sdt(*b"MCFG", 1, &body)
}

fn build_pptt(config: AcpiPlatformConfig) -> Vec<u8> {
    // ACPI 6.5 Processor Properties Topology Table. A single physical
    // package contains one ACPI processor object. Pointers are table-relative.
    let mut body = vec![0u8; 40];
    // Processor Hierarchy Node: physical package (offset 36 in the table).
    body[0] = 0; // Type: Processor Hierarchy Node.
    body[1] = 20;
    put_u32(&mut body, 4, 1 << 0); // Physical Package.
    put_u32(&mut body, 8, 0); // No parent.
    put_u32(&mut body, 12, 0); // No ACPI Processor ID on package node.
    put_u32(&mut body, 16, 0); // No private resources.

    // Processor Hierarchy Node: one CPU, parent pointer references table byte 36.
    body[20] = 0;
    body[21] = 20;
    put_u32(&mut body, 24, 1 << 1); // ACPI Processor ID is valid.
    put_u32(&mut body, 28, 36);
    put_u32(&mut body, 32, config.processor_uid);
    put_u32(&mut body, 36, 0); // No private resource structures.
    build_sdt(*b"PPTT", 3, &body)
}

fn build_fadt(config: AcpiPlatformConfig, dsdt_gpa: u64) -> Vec<u8> {
    // ACPI 6.5 FADT is 276 bytes. Hardware-reduced ARM platforms have no
    // legacy PM register blocks; those fields remain zero. X_DSDT is populated
    // in addition to the 32-bit DSDT field because Guest RAM is below 4 GiB.
    let mut table = vec![0u8; FADT_LENGTH];
    table[0..4].copy_from_slice(b"FACP");
    put_u32(&mut table, 4, FADT_LENGTH as u32);
    table[8] = 6; // FADT major revision.
    table[10..16].copy_from_slice(ACPI_OEM_ID);
    table[16..24].copy_from_slice(ACPI_OEM_TABLE_ID);
    put_u32(&mut table, 24, 1);
    table[28..32].copy_from_slice(b"JITR");
    put_u32(&mut table, 32, 1);
    put_u32(&mut table, 40, dsdt_gpa as u32);
    // Fixed Feature Flags: HARDWARE_REDUCED_ACPI (bit 20).
    put_u32(&mut table, 112, 1 << 20);
    // ARM_BOOT_ARCH: PSCI_COMPLIANT bit 0; PSCI_USE_HVC bit 1 when selected.
    let arm_boot_arch = 1u16 | ((config.psci_use_hvc as u16) << 1);
    put_u16(&mut table, 129, arm_boot_arch);
    table[131] = 5; // ACPI 6.5 minor version.
    put_u64(&mut table, 140, dsdt_gpa);
    let checksum = checksum_byte(&table);
    table[9] = checksum;
    table
}

fn build_dsdt(config: AcpiPlatformConfig) -> Vec<u8> {
    // Minimal AML namespace for one ACPI processor and one PCIe root bridge.
    // The root bridge exposes the same ECAM and BAR0 apertures routed by the
    // GuestSystemBus. This is a discovery description, not a full EDK2 device
    // protocol/driver stack.
    let mut cpu_body = Vec::new();
    cpu_body.extend_from_slice(&[0x08, b'_', b'H', b'I', b'D', 0x0D]);
    cpu_body.extend_from_slice(b"ACPI0007\0");
    cpu_body.extend_from_slice(&[0x08, b'_', b'U', b'I', b'D']);
    cpu_body.extend_from_slice(&aml_integer(config.processor_uid as u64));
    cpu_body.extend_from_slice(&[0x08, b'_', b'S', b'T', b'A', 0x0A, 0x0F]);
    cpu_body.extend_from_slice(&[0x08, b'_', b'C', b'C', b'A', 0x01]);
    let mut cpu_device_body = b"CP00".to_vec();
    cpu_device_body.extend_from_slice(&cpu_body);
    let cpu_device = aml_package(&[0x5B, 0x82], &cpu_device_body)
        .expect("bounded processor AML package must encode");

    let pci_device = build_pci_root_bridge_aml(config)
        .expect("bounded PCI root bridge AML package must encode");
    let mut scope_body = Vec::new();
    scope_body.extend_from_slice(&[0x5C, b'_', b'S', b'B', b'_']);
    scope_body.extend_from_slice(&cpu_device);
    scope_body.extend_from_slice(&pci_device);
    let scope = aml_package(&[0x10], &scope_body)
        .expect("bounded _SB_ AML package must encode");
    build_sdt(*b"DSDT", 2, &scope)
}

fn build_pci_root_bridge_aml(config: AcpiPlatformConfig) -> Result<Vec<u8>, FirmwareError> {
    let mut body = b"PCI0".to_vec();
    // PCI Express root bridge identity and segment/bus numbering.
    body.extend_from_slice(&[0x08, b'_', b'H', b'I', b'D', 0x0D]);
    body.extend_from_slice(b"PNP0A08\0");
    body.extend_from_slice(&[0x08, b'_', b'C', b'I', b'D', 0x0D]);
    body.extend_from_slice(b"PNP0A03\0");
    for (name, value) in [(*b"_SEG", 0u64), (*b"_BBN", config.pci_start_bus as u64), (*b"_UID", 0)] {
        body.push(0x08); // NameOp.
        body.extend_from_slice(&name);
        body.extend_from_slice(&aml_integer(value));
    }
    body.extend_from_slice(&[0x08, b'_', b'C', b'C', b'A', 0x01]);
    body.extend_from_slice(&[0x08, b'_', b'C', b'B', b'A']);
    body.extend_from_slice(&aml_integer(config.ecam_base));

    // _CRS Buffer: one bus-number range plus the assigned NVMe and VirtIO-Net
    // BAR0 MMIO windows. Both QWordMemory resources are fixed and non-prefetchable.
    let mut resources = vec![
        0x88, 0x0D, 0x00, // Word Address Space descriptor, payload length 13.
        0x02, 0x0D, 0x00, // Bus-number producer, min/max fixed.
        0x00, 0x00, // Granularity.
        config.pci_start_bus, 0x00, // Minimum bus.
        config.pci_end_bus, 0x00, // Maximum bus.
        0x00, 0x00, // Translation offset.
    ];
    let bus_count = (u16::from(config.pci_end_bus) - u16::from(config.pci_start_bus) + 1).to_le_bytes();
    resources.extend_from_slice(&bus_count); // Address length, including the 256-bus case.
    let bar_base = crate::guest_bus::GUEST_NVME_BAR0_BASE;
    let bar_length = crate::pci_nvme::NVME_BAR0_SIZE;
    let bar_end = bar_base.checked_add(bar_length - 1).ok_or(FirmwareError::AddressOverflow)?;
    resources.extend_from_slice(&[
        0x8A, 0x2B, 0x00, // QWord Address Space descriptor, payload length 43.
        0x00, 0x0D, 0x01, // Memory producer, min/max fixed, read/write, non-prefetchable.
    ]);
    resources.extend_from_slice(&0u64.to_le_bytes()); // Granularity.
    resources.extend_from_slice(&bar_base.to_le_bytes()); // Minimum.
    resources.extend_from_slice(&bar_end.to_le_bytes()); // Maximum.
    resources.extend_from_slice(&0u64.to_le_bytes()); // Translation offset.
    resources.extend_from_slice(&bar_length.to_le_bytes()); // Address length.
    let virtio_base = crate::guest_bus::GUEST_VIRTIO_NET_BAR0_BASE;
    let virtio_length = crate::virtio_net::VIRTIO_NET_BAR0_SIZE;
    let virtio_end = virtio_base.checked_add(virtio_length - 1).ok_or(FirmwareError::AddressOverflow)?;
    resources.extend_from_slice(&[
        0x8A, 0x2B, 0x00, // QWord Address Space descriptor, payload length 43.
        0x00, 0x0D, 0x01, // Memory producer, min/max fixed, read/write, non-prefetchable.
    ]);
    resources.extend_from_slice(&0u64.to_le_bytes()); // Granularity.
    resources.extend_from_slice(&virtio_base.to_le_bytes()); // Minimum.
    resources.extend_from_slice(&virtio_end.to_le_bytes()); // Maximum.
    resources.extend_from_slice(&0u64.to_le_bytes()); // Translation offset.
    resources.extend_from_slice(&virtio_length.to_le_bytes()); // Address length.
    resources.extend_from_slice(&[0x79, 0x00]); // EndTag.

    let mut buffer_body = aml_integer(resources.len() as u64);
    buffer_body.extend_from_slice(&resources);
    let mut buffer = vec![0x11]; // BufferOp.
    buffer.extend_from_slice(&encode_aml_pkg_length(buffer_body.len())?);
    buffer.extend_from_slice(&buffer_body);
    body.extend_from_slice(&[0x08, b'_', b'C', b'R', b'S']);
    body.extend_from_slice(&buffer);

    // _PRT routes legacy PCI INTA# for the two fixed endpoints to the same
    // GIC SPI IDs used by their runtime device models. Function 0xFFFF means
    // all functions in the slot; Source=Zero selects a direct GSI.
    let mut prt_package_body = vec![2];
    for (device, gsi) in [
        (crate::guest_bus::GUEST_NVME_DEVICE, crate::gicv3::NVME_INTX_GSI_BASE),
        (crate::virtio_net::VIRTIO_NET_PCI_DEVICE, crate::virtio_net::VIRTIO_NET_IRQ),
    ] {
        let mut entry_body = vec![4];
        entry_body.extend_from_slice(&aml_integer((u64::from(device) << 16) | 0xFFFF));
        entry_body.extend_from_slice(&aml_integer(0)); // INTA#.
        entry_body.extend_from_slice(&aml_integer(0)); // Direct GSI, no link device.
        entry_body.extend_from_slice(&aml_integer(u64::from(gsi)));
        prt_package_body.extend_from_slice(&aml_package(&[0x12], &entry_body)?);
    }
    let prt_package = aml_package(&[0x12], &prt_package_body)?;
    let mut prt_method_body = b"_PRT".to_vec();
    prt_method_body.push(0); // MethodFlags: zero arguments, not serialized.
    prt_method_body.push(0xA4); // ReturnOp.
    prt_method_body.extend_from_slice(&prt_package);
    body.extend_from_slice(&aml_package(&[0x14], &prt_method_body)?);

    aml_package(&[0x5B, 0x82], &body)
}

fn aml_integer(value: u64) -> Vec<u8> {
    match value {
        0 => vec![0x00], // ZeroOp.
        1 => vec![0x01], // OneOp.
        0x2..=0xFF => vec![0x0A, value as u8], // BytePrefix.
        0x100..=0xFFFF => {
            let mut output = vec![0x0B]; // WordPrefix.
            output.extend_from_slice(&(value as u16).to_le_bytes());
            output
        }
        0x1_0000..=0xFFFF_FFFF => {
            let mut output = vec![0x0C]; // DWordPrefix.
            output.extend_from_slice(&(value as u32).to_le_bytes());
            output
        }
        _ => {
            let mut output = vec![0x0E]; // QWordPrefix.
            output.extend_from_slice(&value.to_le_bytes());
            output
        }
    }
}

fn encode_aml_pkg_length(body_len: usize) -> Result<Vec<u8>, FirmwareError> {
    for following_bytes in 0..=3usize {
        let encoded_len = body_len.checked_add(following_bytes + 1)
            .ok_or(FirmwareError::AddressOverflow)?;
        let max = if following_bytes == 0 { 0x3Fusize } else { (1usize << (4 + 8 * following_bytes)) - 1 };
        if encoded_len <= max {
            if following_bytes == 0 {
                return Ok(vec![encoded_len as u8]);
            }
            let mut output = Vec::with_capacity(following_bytes + 1);
            output.push(((following_bytes as u8) << 6) | ((encoded_len as u8) & 0x0F));
            for index in 0..following_bytes {
                output.push((encoded_len >> (4 + index * 8)) as u8);
            }
            return Ok(output);
        }
    }
    Err(FirmwareError::InvalidPlatformConfiguration)
}

fn aml_package(opcode: &[u8], body: &[u8]) -> Result<Vec<u8>, FirmwareError> {
    let package_length = encode_aml_pkg_length(body.len())?;
    let mut output = Vec::with_capacity(opcode.len() + package_length.len() + body.len());
    output.extend_from_slice(opcode);
    output.extend_from_slice(&package_length);
    output.extend_from_slice(body);
    Ok(output)
}

fn build_xsdt(entries: &[u64]) -> Vec<u8> {
    let mut body = Vec::with_capacity(entries.len() * 8);
    for entry in entries { body.extend_from_slice(&entry.to_le_bytes()); }
    build_sdt(*b"XSDT", 1, &body)
}

fn build_rsdp(xsdt_gpa: u64) -> Vec<u8> {
    let mut rsdp = vec![0u8; 36];
    rsdp[0..8].copy_from_slice(b"RSD PTR ");
    rsdp[9..15].copy_from_slice(ACPI_OEM_ID);
    rsdp[15] = 2;
    put_u32(&mut rsdp, 16, 0); // RSDT not provided.
    put_u32(&mut rsdp, 20, 36);
    put_u64(&mut rsdp, 24, xsdt_gpa);
    let first_checksum = checksum_byte(&rsdp[..20]);
    rsdp[8] = first_checksum;
    rsdp[32] = 0;
    let extended_checksum = checksum_byte(&rsdp);
    rsdp[32] = extended_checksum;
    rsdp
}

fn build_sdt(signature: [u8; 4], revision: u8, body: &[u8]) -> Vec<u8> {
    let mut table = vec![0u8; 36 + body.len()];
    table[0..4].copy_from_slice(&signature);
    let table_length = table.len() as u32;
    put_u32(&mut table, 4, table_length);
    table[8] = revision;
    table[10..16].copy_from_slice(ACPI_OEM_ID);
    table[16..24].copy_from_slice(ACPI_OEM_TABLE_ID);
    put_u32(&mut table, 24, 1);
    table[28..32].copy_from_slice(b"JITR");
    put_u32(&mut table, 32, 1);
    table[36..].copy_from_slice(body);
    let checksum = checksum_byte(&table);
    table[9] = checksum;
    table
}

fn checksum_byte(bytes: &[u8]) -> u8 {
    0u8.wrapping_sub(bytes.iter().fold(0u8, |sum, byte| sum.wrapping_add(*byte)))
}

fn put_u16(bytes: &mut [u8], offset: usize, value: u16) {
    bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}
fn put_u32(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}
fn put_u64(bytes: &mut [u8], offset: usize, value: u64) {
    bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table_checksum_at(ram: &GuestRam, gpa: u64) -> Vec<u8> {
        let mut header = [0u8; 36];
        ram.read_bytes(gpa, &mut header).unwrap();
        let length = u32::from_le_bytes(header[4..8].try_into().unwrap()) as usize;
        let mut bytes = vec![0u8; length];
        ram.read_bytes(gpa, &mut bytes).unwrap();
        assert!(verify_acpi_checksum(&bytes));
        bytes
    }

    #[test]
    fn firmware_memory_layout_splits_ram_and_marks_acpi_and_mmio_regions() {
        let ram_base = 0x4000_0000;
        let ram = GuestRam::new(ram_base, 0x40_000).unwrap();
        let config = AcpiPlatformConfig::default();
        let tables = install_acpi_tables(&ram, config).unwrap();
        let layout = build_firmware_memory_layout(ram_base, 0x40_000, tables, config).unwrap();
        assert!(layout.validate());
        assert!(layout.regions.iter().any(|region|
            region.memory_type == UefiMemoryType::ConventionalMemory
                && region.physical_start == ram_base && region.length == ACPI_TABLES_OFFSET));
        assert!(layout.regions.iter().any(|region|
            region.memory_type == UefiMemoryType::AcpiReclaimMemory
                && region.physical_start == tables.reserved_base
                && region.length == ACPI_TABLES_RESERVED_SIZE));
        assert!(layout.regions.iter().filter(|region| region.memory_type == UefiMemoryType::MemoryMappedIo).count() == 5);
        assert!(layout.regions.windows(2).all(|pair|
            pair[0].physical_start + pair[0].length <= pair[1].physical_start));
    }

    #[test]
    fn firmware_memory_layout_serializes_standard_efi_memory_descriptors() {
        assert_eq!(std::mem::size_of::<EfiMemoryDescriptor>(), 40);
        let ram_base = 0x4000_0000;
        let ram = GuestRam::new(ram_base, 0x40_000).unwrap();
        let config = AcpiPlatformConfig::default();
        let tables = install_acpi_tables(&ram, config).unwrap();
        let layout = build_firmware_memory_layout(ram_base, 0x40_000, tables, config).unwrap();
        let descriptors = layout.to_efi_memory_descriptors().unwrap();
        assert_eq!(descriptors.len(), layout.regions.len());
        assert!(descriptors.iter().all(|descriptor| descriptor.padding == 0 && descriptor.virtual_start == 0));
        assert!(descriptors.iter().any(|descriptor|
            descriptor.memory_type == UefiMemoryType::AcpiReclaimMemory as u32
                && descriptor.physical_start == tables.reserved_base
                && descriptor.number_of_pages == ACPI_TABLES_RESERVED_SIZE / 0x1000));
        assert!(descriptors.iter().any(|descriptor|
            descriptor.memory_type == UefiMemoryType::MemoryMappedIo as u32
                && descriptor.attributes == 1));
    }

    #[test]
    fn firmware_memory_layout_rejects_ram_overlap_with_platform_mmio() {
        let config = AcpiPlatformConfig::default();
        let ram = GuestRam::new(config.gicd_base, 0x40_000).unwrap();
        let tables = install_acpi_tables(&ram, config).unwrap();
        assert_eq!(build_firmware_memory_layout(config.gicd_base, 0x40_000, tables, config),
            Err(FirmwareError::InvalidPlatformConfiguration));
    }

    #[test]
    fn aml_package_length_uses_multibyte_form_without_truncation() {
        let body = vec![0xAA; 100];
        let package = aml_package(&[0x10], &body).unwrap();
        assert_eq!(package[0], 0x10);
        assert_eq!(package[1] >> 6, 1);
        assert_eq!(package.len(), 1 + 2 + 100);
    }

    #[test]
    fn installs_rsdp_xsdt_and_all_platform_description_tables() {
        let ram = GuestRam::new(0x4000_0000, 0x40_000).unwrap();
        let installed = install_acpi_tables(&ram, AcpiPlatformConfig::default()).unwrap();
        let mut rsdp = [0u8; 36];
        ram.read_bytes(installed.rsdp_gpa, &mut rsdp).unwrap();
        assert_eq!(&rsdp[0..8], b"RSD PTR ");
        assert!(verify_acpi_checksum(&rsdp[..20]));
        assert!(verify_acpi_checksum(&rsdp));
        assert_eq!(u64::from_le_bytes(rsdp[24..32].try_into().unwrap()), installed.xsdt_gpa);
        let xsdt = table_checksum_at(&ram, installed.xsdt_gpa);
        assert_eq!(&xsdt[0..4], b"XSDT");
        assert_eq!(xsdt.len(), 76);
        assert_eq!(u64::from_le_bytes(xsdt[36..44].try_into().unwrap()), installed.fadt_gpa);
        assert_eq!(u64::from_le_bytes(xsdt[68..76].try_into().unwrap()), installed.pptt_gpa);
    }

    #[test]
    fn madt_describes_one_gicv3_cpu_distributor_and_redistributor() {
        let ram = GuestRam::new(0x4000_0000, 0x40_000).unwrap();
        let installed = install_acpi_tables(&ram, AcpiPlatformConfig::default()).unwrap();
        let madt = table_checksum_at(&ram, installed.madt_gpa);
        assert_eq!(&madt[0..4], b"APIC");
        assert_eq!(madt[48], 0x0B);
        assert_eq!(madt[49], 82);
        assert_eq!(madt[48 + 82], 0x0C);
        assert_eq!(u64::from_le_bytes(madt[48 + 82 + 8..48 + 82 + 16].try_into().unwrap()), GICD_BASE);
        assert_eq!(madt[48 + 82 + 20], 3);
        assert_eq!(madt[48 + 82 + 24], 0x0E);
        assert_eq!(u64::from_le_bytes(madt[48 + 82 + 28..48 + 82 + 36].try_into().unwrap()), GICR_BASE);
    }

    #[test]
    fn madt_mpidr_matches_single_processor_mpidr_el1_value() {
        let ram = GuestRam::new(0x4000_0000, 0x40_000).unwrap();
        let installed = install_acpi_tables(&ram, AcpiPlatformConfig::default()).unwrap();
        let madt = table_checksum_at(&ram, installed.madt_gpa);
        // GICC MPIDR field is at MADT table offset 48 + 68.
        assert_eq!(u64::from_le_bytes(madt[116..124].try_into().unwrap()), 0xC000_0000);
    }

    #[test]
    fn gtdt_describes_the_modeled_non_secure_and_virtual_el1_ppis() {
        let ram = GuestRam::new(0x4000_0000, 0x40_000).unwrap();
        let installed = install_acpi_tables(&ram, AcpiPlatformConfig::default()).unwrap();
        let gtdt = table_checksum_at(&ram, installed.gtdt_gpa);
        assert_eq!(&gtdt[0..4], b"GTDT");
        assert_eq!(u32::from_le_bytes(gtdt[56..60].try_into().unwrap()), 30);
        assert_eq!(u32::from_le_bytes(gtdt[64..68].try_into().unwrap()), 27);
        assert_eq!(gtdt.len(), 104);
    }

    #[test]
    fn mcfg_points_to_the_guest_ecam_aperture() {
        let ram = GuestRam::new(0x4000_0000, 0x40_000).unwrap();
        let installed = install_acpi_tables(&ram, AcpiPlatformConfig::default()).unwrap();
        let mcfg = table_checksum_at(&ram, installed.mcfg_gpa);
        assert_eq!(&mcfg[0..4], b"MCFG");
        assert_eq!(u64::from_le_bytes(mcfg[44..52].try_into().unwrap()), GUEST_ECAM_BASE);
        assert_eq!(mcfg[54], 0);
        assert_eq!(mcfg[55], 0);
    }

    #[test]
    fn uefi_configuration_entry_uses_acpi_20_guid_and_rsdp_address() {
        let ram = GuestRam::new(0x4000_0000, 0x40_000).unwrap();
        let installed = install_acpi_tables(&ram, AcpiPlatformConfig::default()).unwrap();
        let entry = installed.uefi_config_table_entry();
        assert_eq!(entry.guid, ACPI_20_TABLE_GUID);
        assert_eq!(entry.table_gpa, installed.rsdp_gpa);
    }

    #[test]
    fn rejects_unaligned_or_overlapping_platform_register_windows() {
        let ram = GuestRam::new(0x4000_0000, 0x40_000).unwrap();
        let unaligned = AcpiPlatformConfig { gicd_base: 0x0800_0001, ..AcpiPlatformConfig::default() };
        assert_eq!(install_acpi_tables(&ram, unaligned), Err(FirmwareError::InvalidPlatformConfiguration));
        let overlap = AcpiPlatformConfig { gicr_base: GICD_BASE, ..AcpiPlatformConfig::default() };
        assert_eq!(install_acpi_tables(&ram, overlap), Err(FirmwareError::InvalidPlatformConfiguration));
        let same_ppi = AcpiPlatformConfig { virtual_el1_timer_gsiv: 30, ..AcpiPlatformConfig::default() };
        assert_eq!(install_acpi_tables(&ram, same_ppi), Err(FirmwareError::InvalidPlatformConfiguration));
    }

    #[test]
    fn rejects_invalid_interrupts_and_insufficient_ram() {
        let ram = GuestRam::new(0x4000_0000, 0x40_000).unwrap();
        let mut invalid = AcpiPlatformConfig::default();
        invalid.non_secure_el1_timer_gsiv = 40;
        assert_eq!(install_acpi_tables(&ram, invalid), Err(FirmwareError::InvalidPlatformConfiguration));
        let small = GuestRam::new(0x4000_0000, 0x1000).unwrap();
        assert_eq!(install_acpi_tables(&small, AcpiPlatformConfig::default()), Err(FirmwareError::InsufficientGuestRam));
    }
    #[test]
    fn pptt_describes_one_package_with_the_configured_processor_uid() {
        let ram = GuestRam::new(0x4000_0000, 0x40_000).unwrap();
        let config = AcpiPlatformConfig { processor_uid: 0x1234_5678, ..AcpiPlatformConfig::default() };
        let installed = install_acpi_tables(&ram, config).unwrap();
        let pptt = table_checksum_at(&ram, installed.pptt_gpa);
        assert_eq!(&pptt[0..4], b"PPTT");
        assert_eq!(pptt[36], 0);
        assert_eq!(pptt[37], 20);
        assert_eq!(u32::from_le_bytes(pptt[40..44].try_into().unwrap()), 1);
        assert_eq!(pptt[56], 0);
        assert_eq!(pptt[57], 20);
        assert_eq!(u32::from_le_bytes(pptt[60..64].try_into().unwrap()), 1 << 1);
        assert_eq!(u32::from_le_bytes(pptt[64..68].try_into().unwrap()), 36);
        assert_eq!(u32::from_le_bytes(pptt[68..72].try_into().unwrap()), 0x1234_5678);
    }

    #[test]
    fn dsdt_processor_uid_uses_full_dword_aml_integer_encoding() {
        let ram = GuestRam::new(0x4000_0000, 0x40_000).unwrap();
        let config = AcpiPlatformConfig { processor_uid: 0x1234_5678, ..AcpiPlatformConfig::default() };
        let installed = install_acpi_tables(&ram, config).unwrap();
        let dsdt = table_checksum_at(&ram, installed.dsdt_gpa);
        assert!(dsdt.windows(9).any(|window| window == [b'U', b'I', b'D', 0x0C, 0x78, 0x56, 0x34, 0x12, 0x08]));
    }

    #[test]
    fn dsdt_pci_prt_routes_nvme_and_virtio_intx_to_runtime_gsis() {
        let ram = GuestRam::new(0x4000_0000, 0x40_000).unwrap();
        let installed = install_acpi_tables(&ram, AcpiPlatformConfig::default()).unwrap();
        let mut header = [0u8; 36];
        ram.read_bytes(installed.dsdt_gpa, &mut header).unwrap();
        let table_len = u32::from_le_bytes(header[4..8].try_into().unwrap()) as usize;
        let mut dsdt = vec![0u8; table_len];
        ram.read_bytes(installed.dsdt_gpa, &mut dsdt).unwrap();
        assert!(dsdt.windows(4).any(|window| window == b"_PRT"));
        let nvme_gsi = aml_integer(u64::from(crate::gicv3::NVME_INTX_GSI_BASE));
        let virtio_gsi = aml_integer(u64::from(crate::virtio_net::VIRTIO_NET_IRQ));
        assert!(dsdt.windows(nvme_gsi.len()).any(|window| window == nvme_gsi.as_slice()));
        assert!(dsdt.windows(virtio_gsi.len()).any(|window| window == virtio_gsi.as_slice()));
    }

    #[test]
    fn dsdt_bus_number_resource_preserves_a_full_256_bus_range() {
        let ram = GuestRam::new(0x4000_0000, 0x40_000).unwrap();
        let config = AcpiPlatformConfig { pci_start_bus: 0, pci_end_bus: 255, ..AcpiPlatformConfig::default() };
        let installed = install_acpi_tables(&ram, config).unwrap();
        let dsdt = table_checksum_at(&ram, installed.dsdt_gpa);
        // WordBusNumber descriptor: length=13, resource type=2, producer
        // flags=0x0D, min=0, max=255, translation=0, address length=256.
        assert!(dsdt.windows(16).any(|window| window == [
            0x88, 0x0D, 0x00, 0x02, 0x0D, 0x00,
            0x00, 0x00, 0x00, 0x00, 0xFF, 0x00,
            0x00, 0x00, 0x00, 0x01,
        ]));
    }

    #[test]
    fn dsdt_exposes_pcie_root_bridge_matching_guest_ecam_and_nvme_bar() {
        let ram = GuestRam::new(0x4000_0000, 0x40_000).unwrap();
        let installed = install_acpi_tables(&ram, AcpiPlatformConfig::default()).unwrap();
        let dsdt = table_checksum_at(&ram, installed.dsdt_gpa);
        assert!(dsdt.windows(8).any(|window| window == b"PNP0A08\0"));
        assert!(dsdt.windows(8).any(|window| window == b"PNP0A03\0"));
        assert!(dsdt.windows(4).any(|window| window == b"_CBA"));
        assert!(dsdt.windows(4).any(|window| window == b"_CRS"));
        assert!(dsdt.windows(3).any(|window| window == [0x02, 0x0D, 0x00]));
        assert!(dsdt.windows(3).any(|window| window == [0x00, 0x0D, 0x01]));
        assert!(dsdt.windows(8).any(|window| window == GUEST_ECAM_BASE.to_le_bytes()));
        assert!(dsdt.windows(8).any(|window| window == crate::guest_bus::GUEST_NVME_BAR0_BASE.to_le_bytes()));
        assert!(dsdt.windows(8).any(|window| window == crate::pci_nvme::NVME_BAR0_SIZE.to_le_bytes()));
        assert!(dsdt.windows(8).any(|window| window == crate::guest_bus::GUEST_VIRTIO_NET_BAR0_BASE.to_le_bytes()));
        assert!(dsdt.windows(8).any(|window| window == crate::virtio_net::VIRTIO_NET_BAR0_SIZE.to_le_bytes()));
    }

    #[test]
    fn fadt_declares_hardware_reduced_acpi_and_matching_psci_smc_conduit() {
        let ram = GuestRam::new(0x4000_0000, 0x40_000).unwrap();
        let installed = install_acpi_tables(&ram, AcpiPlatformConfig::default()).unwrap();
        let fadt = table_checksum_at(&ram, installed.fadt_gpa);
        assert_eq!(&fadt[0..4], b"FACP");
        assert_eq!(fadt.len(), FADT_LENGTH);
        assert_ne!(u32::from_le_bytes(fadt[112..116].try_into().unwrap()) & (1 << 20), 0);
        assert_eq!(u16::from_le_bytes(fadt[129..131].try_into().unwrap()), 1);
        assert_eq!(u64::from_le_bytes(fadt[140..148].try_into().unwrap()), installed.dsdt_gpa);
        let dsdt = table_checksum_at(&ram, installed.dsdt_gpa);
        assert_eq!(&dsdt[0..4], b"DSDT");
        assert!(dsdt.windows(8).any(|window| window == b"ACPI0007"));
    }

    #[test]
    fn fadt_selects_hvc_only_when_the_runtime_conduit_is_hvc() {
        let ram = GuestRam::new(0x4000_0000, 0x40_000).unwrap();
        let config = AcpiPlatformConfig { psci_use_hvc: true, ..AcpiPlatformConfig::default() };
        let installed = install_acpi_tables(&ram, config).unwrap();
        let fadt = table_checksum_at(&ram, installed.fadt_gpa);
        assert_eq!(u16::from_le_bytes(fadt[129..131].try_into().unwrap()), 3);
    }

}
