//! Bounded ARM Generic Timer model for one virtual CPU.
//!
//! The model exposes CNTFRQ/CNTPCT/CNTVCT and the physical/virtual EL1 timer
//! compare/control registers. It drives level-sensitive PPI lines through the
//! Guest GIC model. It deliberately does not model EL2, CNTVOFF, CNTKCTL fine
//! permissions, power states or a hardware counter-control frame.

use crate::guest_bus::GuestSystemBus;
use std::time::Instant;

pub const CNTFRQ_EL0: u16 = 0xCF00;
pub const CNTPCT_EL0: u16 = 0xCF01;
pub const CNTVCT_EL0: u16 = 0xCF02;
pub const CNTP_TVAL_EL0: u16 = 0xCF10;
pub const CNTP_CTL_EL0: u16 = 0xCF11;
pub const CNTP_CVAL_EL0: u16 = 0xCF12;
pub const CNTV_TVAL_EL0: u16 = 0xCF18;
pub const CNTV_CTL_EL0: u16 = 0xCF19;
pub const CNTV_CVAL_EL0: u16 = 0xCF1A;
pub const CNTKCTL_EL1: u16 = 0xC708;

pub const GENERIC_TIMER_FREQUENCY: u64 = 19_200_000;
pub const PHYSICAL_TIMER_PPI: u32 = 30;
pub const VIRTUAL_TIMER_PPI: u32 = 27;

const CTL_ENABLE: u32 = 1;
const CTL_IMASK: u32 = 1 << 1;
const CTL_ISTATUS: u32 = 1 << 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TimerChannel {
    compare_value: u64,
    control: u32,
}

impl Default for TimerChannel {
    fn default() -> Self { Self { compare_value: u64::MAX, control: 0 } }
}

impl TimerChannel {
    fn status(&self, counter: u64) -> u32 {
        let status = if counter >= self.compare_value { CTL_ISTATUS } else { 0 };
        (self.control & (CTL_ENABLE | CTL_IMASK)) | status
    }

    fn asserted(&self, counter: u64) -> bool {
        self.control & CTL_ENABLE != 0
            && self.control & CTL_IMASK == 0
            && counter >= self.compare_value
    }
}

#[derive(Debug)]
pub struct GenericTimer {
    epoch: Instant,
    frequency: u64,
    physical: TimerChannel,
    virtual_timer: TimerChannel,
}

impl Default for GenericTimer {
    fn default() -> Self {
        Self {
            epoch: Instant::now(),
            frequency: GENERIC_TIMER_FREQUENCY,
            physical: TimerChannel::default(),
            virtual_timer: TimerChannel::default(),
        }
    }
}

impl GenericTimer {
    pub fn new() -> Self { Self::default() }

    pub fn frequency(&self) -> u64 { self.frequency }

    pub fn counter(&self) -> u64 {
        let ticks = self.epoch.elapsed().as_nanos()
            .saturating_mul(self.frequency as u128) / 1_000_000_000u128;
        ticks as u64
    }

    pub fn read_sysreg(&self, key: u16) -> Option<u64> {
        let counter = self.counter();
        match key {
            CNTFRQ_EL0 => Some(self.frequency),
            CNTPCT_EL0 | CNTVCT_EL0 => Some(counter),
            CNTP_TVAL_EL0 => Some((self.physical.compare_value.wrapping_sub(counter) as u32 as i32) as i64 as u64),
            CNTP_CTL_EL0 => Some(self.physical.status(counter) as u64),
            CNTP_CVAL_EL0 => Some(self.physical.compare_value),
            CNTV_TVAL_EL0 => Some((self.virtual_timer.compare_value.wrapping_sub(counter) as u32 as i32) as i64 as u64),
            CNTV_CTL_EL0 => Some(self.virtual_timer.status(counter) as u64),
            CNTV_CVAL_EL0 => Some(self.virtual_timer.compare_value),
            _ => None,
        }
    }

    /// Returns true when the key is a writable timer register and was handled.
    pub fn write_sysreg(&mut self, key: u16, value: u64) -> bool {
        let counter = self.counter();
        let channel = match key {
            CNTP_TVAL_EL0 | CNTP_CTL_EL0 | CNTP_CVAL_EL0 => &mut self.physical,
            CNTV_TVAL_EL0 | CNTV_CTL_EL0 | CNTV_CVAL_EL0 => &mut self.virtual_timer,
            _ => return false,
        };
        match key {
            CNTP_TVAL_EL0 | CNTV_TVAL_EL0 => {
                let delta = value as u32 as i32 as i64;
                channel.compare_value = counter.wrapping_add_signed(delta);
            }
            CNTP_CTL_EL0 | CNTV_CTL_EL0 => channel.control = value as u32 & (CTL_ENABLE | CTL_IMASK),
            CNTP_CVAL_EL0 | CNTV_CVAL_EL0 => channel.compare_value = value,
            _ => return false,
        }
        true
    }

    pub fn update_interrupts(&self, bus: &GuestSystemBus) {
        let counter = self.counter();
        let _ = bus.gic_set_ppi_line(PHYSICAL_TIMER_PPI, self.physical.asserted(counter));
        let _ = bus.gic_set_ppi_line(VIRTUAL_TIMER_PPI, self.virtual_timer.asserted(counter));
    }

    #[cfg(test)]
    fn update_interrupts_at(&self, bus: &GuestSystemBus, counter: u64) {
        let _ = bus.gic_set_ppi_line(PHYSICAL_TIMER_PPI, self.physical.asserted(counter));
        let _ = bus.gic_set_ppi_line(VIRTUAL_TIMER_PPI, self.virtual_timer.asserted(counter));
    }

    #[cfg(test)]
    pub(crate) fn set_physical_for_test(&mut self, compare: u64, control: u32) {
        self.physical.compare_value = compare;
        self.physical.control = control;
    }
}

pub fn is_timer_sysreg(key: u16) -> bool {
    matches!(key,
        CNTFRQ_EL0 | CNTPCT_EL0 | CNTVCT_EL0 |
        CNTP_TVAL_EL0 | CNTP_CTL_EL0 | CNTP_CVAL_EL0 |
        CNTV_TVAL_EL0 | CNTV_CTL_EL0 | CNTV_CVAL_EL0)
}

/// CNTKCTL_EL1 controls EL0 visibility of counters and timer registers.
/// CNTFRQ_EL0 is always readable at EL0; physical/virtual counter and timer
/// accesses require their corresponding architectural enable bits.
pub fn el0_timer_access_allowed(key: u16, read: bool, cntkctl: u64) -> bool {
    match key {
        // CNTFRQ_EL0 is read-only and is not gated by CNTKCTL_EL1.
        CNTFRQ_EL0 => read,
        CNTPCT_EL0 => read && (cntkctl & (1 << 0) != 0), // EL0PCTEN
        CNTVCT_EL0 => read && (cntkctl & (1 << 1) != 0), // EL0VCTEN
        CNTP_TVAL_EL0 | CNTP_CTL_EL0 | CNTP_CVAL_EL0 => cntkctl & (1 << 9) != 0, // EL0PTEN
        CNTV_TVAL_EL0 | CNTV_CTL_EL0 | CNTV_CVAL_EL0 => cntkctl & (1 << 8) != 0, // EL0VTEN
        _ => false,
    }
}

pub fn is_read_only_timer_sysreg(key: u16) -> bool {
    matches!(key, CNTFRQ_EL0 | CNTPCT_EL0 | CNTVCT_EL0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::block_device::{BlockDevice, BlockError, BlockGeometry};
    use crate::gicv3::{GicV3, GICR_BASE};
    use crate::guest_bus::{GuestPciRootComplex, GuestSystemBus};
    use crate::guest_memory::GuestRam;
    use crate::nvme::{NvmeController, NvmeInterruptSink};
    use crate::pci_nvme::PciNvmeFunction;
    use std::sync::{Arc, Mutex};

    struct NullDisk;
    impl BlockDevice for NullDisk {
        fn geometry(&self) -> BlockGeometry { BlockGeometry { capacity_bytes: 4096, sector_size: 512, sector_count: 8, writable: false } }
        fn read_sectors(&self, _lba: u64, out: &mut [u8]) -> Result<(), BlockError> { out.fill(0); Ok(()) }
        fn write_sectors(&self, _lba: u64, _input: &[u8]) -> Result<(), BlockError> { Err(BlockError::ReadOnly) }
        fn flush(&self) -> Result<(), BlockError> { Ok(()) }
    }

    fn bus() -> GuestSystemBus {
        let ram = Arc::new(GuestRam::new(0x4000_0000, 0x20_000).unwrap());
        let gic = Arc::new(Mutex::new(GicV3::new()));
        let sink: Arc<dyn NvmeInterruptSink> = gic.clone();
        let nvme = NvmeController::new(ram.clone(), Arc::new(NullDisk), Some(sink));
        GuestSystemBus::new_with_gic(
            ram,
            GuestPciRootComplex::new(PciNvmeFunction::new(nvme)),
            Some(gic),
        ).unwrap()
    }

    #[test]
    fn timer_frequency_and_counter_registers_are_monotonic() {
        let timer = GenericTimer::new();
        assert_eq!(timer.read_sysreg(CNTFRQ_EL0), Some(19_200_000));
        let before = timer.read_sysreg(CNTPCT_EL0).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(2));
        let after = timer.read_sysreg(CNTPCT_EL0).unwrap();
        assert!(after > before);
    }

    #[test]
    fn physical_timer_asserts_and_deasserts_level_ppi() {
        let bus = bus();
        // Enable PPI 30 in the redistributor and Group 1 at the CPU interface.
        bus.write_u32(GICR_BASE + 0x1_0100, 1 << PHYSICAL_TIMER_PPI).unwrap();
        bus.gic_write_sysreg(crate::gicv3::ICC_IGRPEN1_EL1, 1);
        let mut timer = GenericTimer::new();
        timer.set_physical_for_test(100, CTL_ENABLE);
        timer.update_interrupts_at(&bus, 100);
        assert!(bus.gic_has_pending());
        assert_eq!(bus.gic_acknowledge(), Some(PHYSICAL_TIMER_PPI));
        bus.gic_end_of_interrupt(PHYSICAL_TIMER_PPI).unwrap();
        assert!(bus.gic_has_pending()); // Level remains asserted through EOI.
        timer.set_physical_for_test(u64::MAX, 0);
        timer.update_interrupts_at(&bus, 101);
        assert!(!bus.gic_has_pending());
    }

    #[test]
    fn timer_value_and_control_registers_follow_architectural_fields() {
        let mut timer = GenericTimer::new();
        timer.write_sysreg(CNTP_CVAL_EL0, 1234);
        timer.write_sysreg(CNTP_CTL_EL0, 1);
        assert_eq!(timer.read_sysreg(CNTP_CVAL_EL0), Some(1234));
        assert_eq!(timer.read_sysreg(CNTP_CTL_EL0).unwrap() & 3, 1);
        assert!(is_read_only_timer_sysreg(CNTPCT_EL0));
        assert!(!is_read_only_timer_sysreg(CNTP_CTL_EL0));
        assert!(el0_timer_access_allowed(CNTFRQ_EL0, true, 0));
        assert!(!el0_timer_access_allowed(CNTPCT_EL0, true, 0));
        assert!(el0_timer_access_allowed(CNTPCT_EL0, true, 1));
        assert!(!el0_timer_access_allowed(CNTPCT_EL0, false, 1));
        assert!(!el0_timer_access_allowed(CNTP_CTL_EL0, true, 1));
        assert!(el0_timer_access_allowed(CNTP_CTL_EL0, true, 1 << 9));
        assert!(el0_timer_access_allowed(CNTV_CVAL_EL0, false, 1 << 8));
    }
}
