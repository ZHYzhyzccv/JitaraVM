//! Single-CPU GICv3 software model used by the GuestSystemBus and NVMe IRQ sink.
//!
//! Implements a bounded GICD/GICR register subset plus the ICC_* system
//! registers required for Group-1 interrupt acknowledge/EOI. This is not a
//! complete GICv3 implementation: no ITS/LPI, security states, affinity routing
//! across multiple redistributors, GICv4, or full priority/binary-point logic.

use crate::nvme::NvmeInterruptSink;
use std::sync::Mutex;

pub const GICD_BASE: u64 = 0x0800_0000;
pub const GICD_SIZE: u64 = 0x1_0000;
pub const GICR_BASE: u64 = 0x080A_0000;
pub const GICR_SIZE: u64 = 0x2_0000;
pub const GICD_CTLR: u64 = 0x0000;
pub const GICD_TYPER: u64 = 0x0004;
pub const GICD_IIDR: u64 = 0x0008;
pub const GICD_IGROUPR: u64 = 0x0080;
pub const GICD_ISENABLER: u64 = 0x0100;
pub const GICD_ICENABLER: u64 = 0x0180;
pub const GICD_ISPENDR: u64 = 0x0200;
pub const GICD_ICPENDR: u64 = 0x0280;
pub const GICD_IPRIORITYR: u64 = 0x0400;
pub const GICD_ICFGR: u64 = 0x0C00;
pub const GICD_IROUTER: u64 = 0x6000;

/// First SPI used by the NVMe PCI INTx model (vector zero).
pub const NVME_INTX_GSI_BASE: u32 = 64;

pub const ICC_PMR_EL1: u16 = 0xC430;
pub const ICC_BPR1_EL1: u16 = 0xC663;
pub const ICC_IAR1_EL1: u16 = 0xC660;
pub const ICC_EOIR1_EL1: u16 = 0xC661;
pub const ICC_HPPIR1_EL1: u16 = 0xC662;
pub const ICC_CTLR_EL1: u16 = 0xC664;
pub const ICC_SRE_EL1: u16 = 0xC665;
pub const ICC_IGRPEN1_EL1: u16 = 0xC667;

const MAX_INTERRUPT_ID: usize = 127;
const SPURIOUS_INTERRUPT_ID: u32 = 1023;
const GICR_SGI_BASE: u64 = 0x1_0000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GicError {
    InvalidWidth,
    Unaligned,
    OutOfRange,
    InvalidInterruptId,
}

#[derive(Debug)]
pub struct GicV3 {
    distributor_enabled: bool,
    redistributor_wake: bool,
    group1_enabled: bool,
    system_register_enable: bool,
    priority_mask: u8,
    binary_point: u8,
    enabled: Vec<bool>,
    pending: Vec<bool>,
    active: Vec<bool>,
    line_asserted: Vec<bool>,
    group1: Vec<bool>,
    priority: Vec<u8>,
    config: Vec<u32>,
    route: Vec<u64>,
    active_stack: Vec<u32>,
    pub raised_count: u64,
    pub acknowledged_count: u64,
    pub eoi_count: u64,
}

impl Default for GicV3 {
    fn default() -> Self {
        let count = MAX_INTERRUPT_ID + 1;
        Self {
            distributor_enabled: false,
            redistributor_wake: true,
            group1_enabled: false,
            system_register_enable: true,
            priority_mask: 0xFF,
            binary_point: 0,
            enabled: vec![false; count],
            pending: vec![false; count],
            active: vec![false; count],
            line_asserted: vec![false; count],
            group1: vec![true; count],
            priority: vec![0xA0; count],
            config: vec![0; 32],
            route: vec![0; count],
            active_stack: Vec::new(),
            raised_count: 0,
            acknowledged_count: 0,
            eoi_count: 0,
        }
    }
}

impl GicV3 {
    pub fn new() -> Self { Self::default() }

    pub fn raise_spi(&mut self, intid: u32) -> Result<(), GicError> {
        let index = intid as usize;
        if index < 32 || index > MAX_INTERRUPT_ID { return Err(GicError::InvalidInterruptId); }
        self.pending[index] = true;
        self.raised_count = self.raised_count.wrapping_add(1);
        Ok(())
    }

    /// Model a level-sensitive SPI line, used by PCI INTx devices. The line
    /// remains pending after EOI until the device deasserts its interrupt.
    pub fn set_spi_line(&mut self, intid: u32, asserted: bool) -> Result<(), GicError> {
        let index = intid as usize;
        if index < 32 || index > MAX_INTERRUPT_ID { return Err(GicError::InvalidInterruptId); }
        let was_asserted = self.line_asserted[index];
        self.line_asserted[index] = asserted;
        if asserted && !was_asserted {
            self.pending[index] = true;
            self.raised_count = self.raised_count.wrapping_add(1);
        } else if !asserted && !self.active[index] {
            self.pending[index] = false;
        }
        Ok(())
    }

    /// Raise a per-CPU PPI (INTID 16..31) on the single modeled redistributor.
    pub fn raise_ppi(&mut self, intid: u32) -> Result<(), GicError> {
        let index = intid as usize;
        if !(16..32).contains(&index) { return Err(GicError::InvalidInterruptId); }
        self.pending[index] = true;
        self.raised_count = self.raised_count.wrapping_add(1);
        Ok(())
    }

    /// Model a level-sensitive PPI line. An asserted line becomes pending again
    /// after EOI until the device deasserts it.
    pub fn set_ppi_line(&mut self, intid: u32, asserted: bool) -> Result<(), GicError> {
        let index = intid as usize;
        if !(16..32).contains(&index) { return Err(GicError::InvalidInterruptId); }
        let was_asserted = self.line_asserted[index];
        self.line_asserted[index] = asserted;
        if asserted && !was_asserted {
            self.pending[index] = true;
            self.raised_count = self.raised_count.wrapping_add(1);
        } else if !asserted {
            self.pending[index] = false;
        }
        Ok(())
    }

    pub fn system_register_access_enabled(&self) -> bool {
        self.system_register_enable
    }

    pub fn has_pending(&self) -> bool {
        self.group1_enabled && self.pending_candidate().is_some()
    }

    pub fn acknowledge(&mut self) -> u32 {
        // ICC_IAR1_EL1 only acknowledges Group 1 interrupts when the Group 1
        // CPU interface is enabled. A direct register read while disabled
        // returns a spurious INTID and must not consume pending state.
        if !self.group1_enabled {
            return SPURIOUS_INTERRUPT_ID;
        }
        let Some(intid) = self.pending_candidate() else { return SPURIOUS_INTERRUPT_ID; };
        let index = intid as usize;
        self.pending[index] = false;
        self.active[index] = true;
        self.active_stack.push(intid);
        self.acknowledged_count = self.acknowledged_count.wrapping_add(1);
        intid
    }

    pub fn end_of_interrupt(&mut self, intid: u32) -> Result<(), GicError> {
        let index = intid as usize;
        if index > MAX_INTERRUPT_ID { return Err(GicError::InvalidInterruptId); }
        if let Some(position) = self.active_stack.iter().rposition(|active| *active == intid) {
            self.active_stack.remove(position);
        }
        self.active[index] = false;
        if self.line_asserted[index] {
            self.pending[index] = true;
        }
        self.eoi_count = self.eoi_count.wrapping_add(1);
        Ok(())
    }

    fn pending_candidate(&self) -> Option<u32> {
        (16..=MAX_INTERRUPT_ID)
            .filter(|id| {
                let enabled_domain = if *id < 32 { self.redistributor_wake } else { self.distributor_enabled };
                enabled_domain && self.enabled[*id] && self.pending[*id] && !self.active[*id]
                    && self.group1[*id] && self.priority[*id] < self.priority_mask
            })
            .min_by_key(|id| (self.priority[*id], *id))
            .map(|id| id as u32)
    }

    pub fn read_distributor(&self, offset: u64, width: u8) -> Result<u64, GicError> {
        if (GICD_IPRIORITYR..GICD_IPRIORITYR + 0x80).contains(&offset) {
            if !matches!(width, 1 | 2 | 4) { return Err(GicError::InvalidWidth); }
            return self.read_priority(offset - GICD_IPRIORITYR, width);
        }
        validate_access(offset, width)?;
        let value: u64 = match offset {
            GICD_CTLR => u64::from(u32::from(self.distributor_enabled) << 1),
            GICD_TYPER => 3, // 128 interrupt IDs implemented (ITLinesNumber=3).
            GICD_IIDR => 0x0100_2043,
            o if in_word_array(o, GICD_IGROUPR, 0x80) => u64::from(self.read_bit_word(&self.group1, o - GICD_IGROUPR)),
            o if in_word_array(o, GICD_ISENABLER, 0x80) => u64::from(self.read_bit_word(&self.enabled, o - GICD_ISENABLER)),
            o if in_word_array(o, GICD_ICENABLER, 0x80) => u64::from(self.read_bit_word(&self.enabled, o - GICD_ICENABLER)),
            o if in_word_array(o, GICD_ISPENDR, 0x80) => u64::from(self.read_bit_word(&self.pending, o - GICD_ISPENDR)),
            o if in_word_array(o, GICD_ICPENDR, 0x80) => u64::from(self.read_bit_word(&self.pending, o - GICD_ICPENDR)),
            o if (GICD_IPRIORITYR..GICD_IPRIORITYR + 0x80).contains(&o) => self.read_priority(o - GICD_IPRIORITYR, width)?,
            o if (GICD_ICFGR..GICD_ICFGR + 0x80).contains(&o) => u64::from(self.config[((o - GICD_ICFGR) / 4) as usize]),
            o if (GICD_IROUTER..GICD_IROUTER + 0x400).contains(&o) => {
                let id = ((o - GICD_IROUTER) / 8) as usize + 32;
                *self.route.get(id).ok_or(GicError::OutOfRange)?
            }
            _ => 0,
        };
        extract_width(value as u64, offset, width)
    }

    pub fn write_distributor(&mut self, offset: u64, width: u8, value: u64) -> Result<(), GicError> {
        validate_access(offset, width)?;
        let priority_access = (GICD_IPRIORITYR..GICD_IPRIORITYR + 0x80).contains(&offset);
        if !priority_access && width != 4 && !(width == 8 && (GICD_IROUTER..GICD_IROUTER + 0x400).contains(&offset)) {
            return Err(GicError::InvalidWidth);
        }
        if priority_access && !matches!(width, 1 | 2 | 4) { return Err(GicError::InvalidWidth); }
        match offset {
            GICD_CTLR => self.distributor_enabled = value as u32 & 0b10 != 0,
            o if in_word_array(o, GICD_IGROUPR, 0x80) => self.write_bit_word(o - GICD_IGROUPR, value as u32, BitArray::Group),
            o if in_word_array(o, GICD_ISENABLER, 0x80) => self.write_bit_word(o - GICD_ISENABLER, value as u32, BitArray::Enable),
            o if in_word_array(o, GICD_ICENABLER, 0x80) => self.write_bit_word(o - GICD_ICENABLER, value as u32, BitArray::Disable),
            o if in_word_array(o, GICD_ISPENDR, 0x80) => self.write_bit_word(o - GICD_ISPENDR, value as u32, BitArray::SetPending),
            o if in_word_array(o, GICD_ICPENDR, 0x80) => self.write_bit_word(o - GICD_ICPENDR, value as u32, BitArray::ClearPending),
            o if priority_access => self.write_priority(o - GICD_IPRIORITYR, width, value as u32)?,
            o if (GICD_ICFGR..GICD_ICFGR + 0x80).contains(&o) => {
                let index = ((o - GICD_ICFGR) / 4) as usize;
                if let Some(slot) = self.config.get_mut(index) { *slot = value as u32 & 0xAAAA_AAAA; }
            }
            o if (GICD_IROUTER..GICD_IROUTER + 0x400).contains(&o) => {
                let id = ((o - GICD_IROUTER) / 8) as usize + 32;
                if id > MAX_INTERRUPT_ID || (value & 0xFFFF_FFFF_FFFF_FF00) != 0 { return Err(GicError::OutOfRange); }
                self.route[id] = value;
            }
            _ => {}
        }
        Ok(())
    }

    pub fn read_redistributor(&self, offset: u64, width: u8) -> Result<u64, GicError> {
        validate_access(offset, width)?;
        let value = if offset < GICR_SGI_BASE {
            match offset {
                0x0000 => 0,
                0x0004 => 0x0000_0043,
                0x0008 => (1u64 << 4) | (0u64 << 8), // Last redistributor, Affinity 0.
                0x0014 => if self.redistributor_wake { 0 } else { 1 << 1 },
                _ => 0,
            }
        } else {
            let sgi = offset - GICR_SGI_BASE;
            match sgi {
                0x0080 => self.read_local_bit_word(&self.group1),
                0x0100 => self.read_local_bit_word(&self.enabled),
                0x0180 => self.read_local_bit_word(&self.enabled),
                0x0200 => self.read_local_bit_word(&self.pending),
                0x0280 => self.read_local_bit_word(&self.pending),
                o if (0x0400..0x0420).contains(&o) => self.read_priority(o, width)?,
                _ => 0,
            }
        };
        extract_width(value, offset, width)
    }

    pub fn write_redistributor(&mut self, offset: u64, width: u8, value: u64) -> Result<(), GicError> {
        validate_access(offset, width)?;
        if width != 4 { return Err(GicError::InvalidWidth); }
        if offset < GICR_SGI_BASE {
            if offset == 0x0014 { self.redistributor_wake = value as u32 & (1 << 1) == 0; }
            return Ok(());
        }
        let sgi = offset - GICR_SGI_BASE;
        match sgi {
            0x0080 => self.write_local_bit_word(value as u32, BitArray::Group),
            0x0100 => self.write_local_bit_word(value as u32, BitArray::Enable),
            0x0180 => self.write_local_bit_word(value as u32, BitArray::Disable),
            0x0200 => self.write_local_bit_word(value as u32, BitArray::SetPending),
            0x0280 => self.write_local_bit_word(value as u32, BitArray::ClearPending),
            o if (0x0400..0x0420).contains(&o) => self.write_priority(o, width, value as u32)?,
            _ => {}
        }
        Ok(())
    }

    pub fn read_sysreg(&mut self, key: u16) -> Option<u64> {
        match key {
            ICC_PMR_EL1 => Some(self.priority_mask as u64),
            ICC_BPR1_EL1 => Some(self.binary_point as u64),
            ICC_IAR1_EL1 => Some(self.acknowledge() as u64),
            ICC_HPPIR1_EL1 => Some(self.pending_candidate().unwrap_or(SPURIOUS_INTERRUPT_ID) as u64),
            ICC_CTLR_EL1 => Some(0),
            ICC_SRE_EL1 => Some(if self.system_register_enable { 1 } else { 0 }),
            ICC_IGRPEN1_EL1 => Some(if self.group1_enabled { 1 } else { 0 }),
            _ => None,
        }
    }

    pub fn write_sysreg(&mut self, key: u16, value: u64) -> bool {
        match key {
            ICC_PMR_EL1 => { self.priority_mask = value as u8; true }
            ICC_BPR1_EL1 => { self.binary_point = (value as u8) & 0x7; true }
            ICC_EOIR1_EL1 => self.end_of_interrupt(value as u32).is_ok(),
            ICC_SRE_EL1 => { self.system_register_enable = value & 1 != 0; true }
            ICC_IGRPEN1_EL1 => { self.group1_enabled = value & 1 != 0; true }
            _ => false,
        }
    }

    fn read_bit_word(&self, bits: &[bool], offset: u64) -> u32 {
        let first = ((offset / 4) * 32) as usize;
        (0..32).fold(0u32, |word, bit| if bits.get(first + bit).copied().unwrap_or(false) { word | (1 << bit) } else { word })
    }

    fn write_bit_word(&mut self, offset: u64, value: u32, which: BitArray) {
        let first = ((offset / 4) * 32) as usize;
        for bit in 0..32 {
            let index = first + bit;
            if index >= self.enabled.len() { break; }
            let set = value & (1 << bit) != 0;
            match which {
                // IGROUPR is a normal read/write bitmap: both 1 and 0 writes
                // are meaningful. The other arrays are write-one set/clear.
                BitArray::Group => self.group1[index] = set,
                BitArray::Enable if set => self.enabled[index] = true,
                BitArray::Disable if set => self.enabled[index] = false,
                BitArray::SetPending if set => self.pending[index] = true,
                BitArray::ClearPending if set => self.pending[index] = false,
                _ => {}
            }
        }
    }

    fn read_local_bit_word(&self, bits: &[bool]) -> u64 {
        (0..32).fold(0u64, |word, bit| if bits.get(bit).copied().unwrap_or(false) { word | (1 << bit) } else { word })
    }

    fn write_local_bit_word(&mut self, value: u32, which: BitArray) {
        self.write_bit_word(0, value, which);
    }

    fn read_priority(&self, offset: u64, width: u8) -> Result<u64, GicError> {
        let start = offset as usize;
        let mut value = 0u64;
        for index in 0..width as usize {
            let id = start + index;
            let byte = self.priority.get(id).copied().unwrap_or(0);
            value |= u64::from(byte) << (index * 8);
        }
        Ok(value)
    }

    fn write_priority(&mut self, offset: u64, width: u8, value: u32) -> Result<(), GicError> {
        let start = offset as usize;
        for index in 0..width as usize {
            let slot = self.priority.get_mut(start + index).ok_or(GicError::OutOfRange)?;
            *slot = (value >> (index * 8)) as u8 & 0xF8;
        }
        Ok(())
    }
}

impl NvmeInterruptSink for Mutex<GicV3> {
    fn raise(&self, vector: u16) {
        let intid = NVME_INTX_GSI_BASE.saturating_add(u32::from(vector));
        let mut gic = self.lock().unwrap_or_else(|p| p.into_inner());
        // This sink models legacy PCI INTx as a level-held line. The current
        // bounded NVMe model does not yet provide full INTx deassert tracking,
        // so it retains the pulse path until its controller exposes clear state.
        let _ = gic.raise_spi(intid);
    }
}

#[derive(Clone, Copy)]
enum BitArray { Group, Enable, Disable, SetPending, ClearPending }

fn validate_access(offset: u64, width: u8) -> Result<(), GicError> {
    if !matches!(width, 1 | 2 | 4 | 8) { return Err(GicError::InvalidWidth); }
    if width > 1 && offset % u64::from(width) != 0 { return Err(GicError::Unaligned); }
    Ok(())
}

fn in_word_array(offset: u64, base: u64, size: u64) -> bool {
    offset >= base && offset < base + size && (offset - base) % 4 == 0
}

fn extract_width(value: u64, offset: u64, width: u8) -> Result<u64, GicError> {
    if width == 8 { return Ok(value); }
    let shift = ((offset & 3) * 8) as u32;
    let mask = match width { 1 => 0xFF, 2 => 0xFFFF, 4 => 0xFFFF_FFFF, _ => return Err(GicError::InvalidWidth) };
    Ok((value >> shift) & mask)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spi_is_pending_then_acknowledged_and_eoied() {
        let mut gic = GicV3::new();
        gic.write_distributor(GICD_CTLR, 4, 2).unwrap();
        gic.write_distributor(GICD_ISENABLER + 8, 4, 1).unwrap(); // INTID 64
        gic.write_sysreg(ICC_IGRPEN1_EL1, 1);
        gic.raise_spi(64).unwrap();
        assert!(gic.has_pending());
        assert_eq!(gic.acknowledge(), 64);
        assert!(!gic.has_pending());
        gic.end_of_interrupt(64).unwrap();
        assert_eq!(gic.eoi_count, 1);
    }

    #[test]
    fn level_sensitive_spi_re_pends_after_eoi_until_device_deasserts() {
        let mut gic = GicV3::new();
        gic.write_distributor(GICD_CTLR, 4, 2).unwrap();
        // INTID 48 is in the second 32-bit enable word (offset +4), bit 16.
        gic.write_distributor(GICD_ISENABLER + 4, 4, 1 << 16).unwrap();
        gic.write_sysreg(ICC_IGRPEN1_EL1, 1);
        gic.set_spi_line(48, true).unwrap();
        assert_eq!(gic.acknowledge(), 48);
        gic.end_of_interrupt(48).unwrap();
        assert!(gic.has_pending(), "asserted level must re-pend after EOI");
        assert_eq!(gic.acknowledge(), 48);
        gic.set_spi_line(48, false).unwrap();
        gic.end_of_interrupt(48).unwrap();
        assert!(!gic.has_pending(), "deasserted level must not re-pend");
    }

    #[test]
    fn iar_returns_spurious_and_preserves_pending_when_group1_is_disabled() {
        let mut gic = GicV3::new();
        gic.write_distributor(GICD_CTLR, 4, 2).unwrap();
        gic.write_distributor(GICD_ISENABLER + 8, 4, 1).unwrap();
        gic.raise_spi(64).unwrap();
        assert_eq!(gic.read_sysreg(ICC_IAR1_EL1), Some(SPURIOUS_INTERRUPT_ID as u64));
        assert_eq!(gic.pending[64], true);
        gic.write_sysreg(ICC_IGRPEN1_EL1, 1);
        assert_eq!(gic.read_sysreg(ICC_IAR1_EL1), Some(64));
    }

    #[test]
    fn igroupr_is_read_write_while_enable_and_pending_arrays_are_write_one() {
        let mut gic = GicV3::new();
        // INTID 64 is Group 1 by reset default; writing zero moves it to Group 0.
        gic.write_distributor(GICD_IGROUPR + 8, 4, 0).unwrap();
        assert_eq!(gic.read_distributor(GICD_IGROUPR + 8, 4).unwrap(), 0);
        gic.write_distributor(GICD_IGROUPR + 8, 4, 1).unwrap();
        assert_eq!(gic.read_distributor(GICD_IGROUPR + 8, 4).unwrap(), 1);
        // A pending Group 0 SPI is not acknowledgeable through IAR1.
        gic.write_distributor(GICD_CTLR, 4, 2).unwrap();
        gic.write_distributor(GICD_ISENABLER + 8, 4, 1).unwrap();
        gic.raise_spi(64).unwrap();
        gic.write_distributor(GICD_IGROUPR + 8, 4, 0).unwrap();
        gic.write_sysreg(ICC_IGRPEN1_EL1, 1);
        assert_eq!(gic.read_sysreg(ICC_IAR1_EL1), Some(SPURIOUS_INTERRUPT_ID as u64));
        // ISENABLER is W1S; zero does not clear an enabled bit.
        gic.write_distributor(GICD_ISENABLER + 8, 4, 1).unwrap();
        gic.write_distributor(GICD_ISENABLER + 8, 4, 0).unwrap();
        assert_eq!(gic.read_distributor(GICD_ISENABLER + 8, 4).unwrap(), 1);
    }

    #[test]
    fn priority_mask_and_disabled_interrupts_block_delivery() {
        let mut gic = GicV3::new();
        gic.write_distributor(GICD_CTLR, 4, 2).unwrap();
        gic.write_sysreg(ICC_IGRPEN1_EL1, 1);
        gic.raise_spi(64).unwrap();
        assert_eq!(gic.acknowledge(), SPURIOUS_INTERRUPT_ID);
        gic.write_distributor(GICD_ISENABLER + 8, 4, 1).unwrap();
        gic.write_sysreg(ICC_PMR_EL1, 0x80);
        assert_eq!(gic.acknowledge(), SPURIOUS_INTERRUPT_ID);
    }

    #[test]
    fn redistributor_enables_and_delivers_ppi() {
        let mut gic = GicV3::new();
        gic.write_sysreg(ICC_IGRPEN1_EL1, 1);
        gic.write_redistributor(GICR_SGI_BASE + 0x0100, 4, 1 << 30).unwrap(); // PPI 30
        gic.raise_ppi(30).unwrap();
        assert_eq!(gic.acknowledge(), 30);
        gic.end_of_interrupt(30).unwrap();
    }

    #[test]
    fn level_ppi_re_pends_after_eoi_until_deasserted() {
        let mut gic = GicV3::new();
        gic.write_sysreg(ICC_IGRPEN1_EL1, 1);
        gic.write_redistributor(GICR_SGI_BASE + 0x0100, 4, 1 << 30).unwrap();
        gic.set_ppi_line(30, true).unwrap();
        assert_eq!(gic.acknowledge(), 30);
        gic.end_of_interrupt(30).unwrap();
        assert_eq!(gic.acknowledge(), 30);
        gic.set_ppi_line(30, false).unwrap();
        gic.end_of_interrupt(30).unwrap();
        assert_eq!(gic.acknowledge(), SPURIOUS_INTERRUPT_ID);
    }

    #[test]
    fn distributor_pending_register_is_guest_visible() {
        let mut gic = GicV3::new();
        gic.raise_spi(65).unwrap();
        assert_eq!(gic.read_distributor(GICD_ISPENDR + 8, 4).unwrap(), 2);
        gic.write_distributor(GICD_ICPENDR + 8, 4, 2).unwrap();
        assert_eq!(gic.read_distributor(GICD_ISPENDR + 8, 4).unwrap(), 0);
    }
}
