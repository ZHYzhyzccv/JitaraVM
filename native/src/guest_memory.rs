//! Stable guest-physical RAM backing shared by CPU bus accesses and device DMA.
//!
//! This is a flat, bounded RAM window for the current machine prototype. It is
//! deliberately separate from Guest virtual-address translation: NVMe PRPs
//! contain guest-physical addresses and must resolve only into RAM, never MMIO.

use crate::nvme::{GuestMemoryError, GuestPhysicalMemory};
use std::sync::RwLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuestRamError {
    InvalidSize,
    AddressOverflow,
    OutOfRange,
}

/// Fixed-size guest RAM. The allocation never moves after construction, so
/// range validation remains stable while DMA reads/writes use the same object.
pub struct GuestRam {
    base_gpa: u64,
    bytes: RwLock<Box<[u8]>>,
}

impl GuestRam {
    pub fn new(base_gpa: u64, size: usize) -> Result<Self, GuestRamError> {
        if size == 0 || size > 1024 * 1024 * 1024 {
            return Err(GuestRamError::InvalidSize);
        }
        base_gpa
            .checked_add(u64::try_from(size).map_err(|_| GuestRamError::AddressOverflow)?)
            .ok_or(GuestRamError::AddressOverflow)?;
        Ok(Self {
            base_gpa,
            bytes: RwLock::new(vec![0u8; size].into_boxed_slice()),
        })
    }

    pub fn base_gpa(&self) -> u64 {
        self.base_gpa
    }

    pub fn size(&self) -> usize {
        self.bytes.read().unwrap_or_else(|poisoned| poisoned.into_inner()).len()
    }

    pub fn end_gpa(&self) -> u64 {
        self.base_gpa + self.size() as u64
    }

    pub fn contains_range(&self, address: u64, length: usize) -> bool {
        self.range(address, length).is_ok()
    }

    fn range(&self, address: u64, length: usize) -> Result<std::ops::Range<usize>, GuestRamError> {
        let relative = address.checked_sub(self.base_gpa).ok_or(GuestRamError::OutOfRange)?;
        let start = usize::try_from(relative).map_err(|_| GuestRamError::AddressOverflow)?;
        let end = start.checked_add(length).ok_or(GuestRamError::AddressOverflow)?;
        let size = self.bytes.read().unwrap_or_else(|poisoned| poisoned.into_inner()).len();
        if end > size {
            return Err(GuestRamError::OutOfRange);
        }
        Ok(start..end)
    }

    pub fn read_bytes(&self, address: u64, output: &mut [u8]) -> Result<(), GuestRamError> {
        // Validate even zero-length operations. This keeps the API contract
        // consistent with validate_range and prevents an invalid GPA from
        // being silently accepted just because the buffer is empty.
        let range = self.range(address, output.len())?;
        if output.is_empty() {
            return Ok(());
        }
        let bytes = self.bytes.read().unwrap_or_else(|poisoned| poisoned.into_inner());
        output.copy_from_slice(&bytes[range]);
        Ok(())
    }

    pub fn write_bytes(&self, address: u64, input: &[u8]) -> Result<(), GuestRamError> {
        let range = self.range(address, input.len())?;
        if input.is_empty() {
            return Ok(());
        }
        let mut bytes = self.bytes.write().unwrap_or_else(|poisoned| poisoned.into_inner());
        bytes[range].copy_from_slice(input);
        Ok(())
    }
}

impl GuestPhysicalMemory for GuestRam {
    fn validate_range(&self, address: u64, length: usize) -> Result<(), GuestMemoryError> {
        self.range(address, length).map(|_| ()).map_err(|error| match error {
            GuestRamError::AddressOverflow => GuestMemoryError::AddressOverflow,
            GuestRamError::InvalidSize | GuestRamError::OutOfRange => GuestMemoryError::OutOfRange,
        })
    }

    fn read(&self, address: u64, output: &mut [u8]) -> Result<(), GuestMemoryError> {
        self.read_bytes(address, output).map_err(|error| match error {
            GuestRamError::AddressOverflow => GuestMemoryError::AddressOverflow,
            GuestRamError::InvalidSize | GuestRamError::OutOfRange => GuestMemoryError::OutOfRange,
        })
    }

    fn write(&self, address: u64, input: &[u8]) -> Result<(), GuestMemoryError> {
        self.write_bytes(address, input).map_err(|error| match error {
            GuestRamError::AddressOverflow => GuestMemoryError::AddressOverflow,
            GuestRamError::InvalidSize | GuestRamError::OutOfRange => GuestMemoryError::OutOfRange,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ram_reads_and_writes_with_guest_physical_base() {
        let ram = GuestRam::new(0x4000_0000, 0x2000).unwrap();
        ram.write_bytes(0x4000_0100, &[1, 2, 3, 4]).unwrap();
        let mut output = [0u8; 4];
        ram.read_bytes(0x4000_0100, &mut output).unwrap();
        assert_eq!(output, [1, 2, 3, 4]);
    }

    #[test]
    fn ram_rejects_underflow_overflow_and_ranges_outside_ram() {
        let ram = GuestRam::new(0x4000_0000, 0x1000).unwrap();
        assert_eq!(ram.validate_range(0x3FFF_FFFF, 1), Err(GuestMemoryError::OutOfRange));
        assert_eq!(ram.validate_range(0x4000_1000, 1), Err(GuestMemoryError::OutOfRange));
        assert_eq!(ram.validate_range(u64::MAX - 1, 8), Err(GuestMemoryError::AddressOverflow));
    }

    #[test]
    fn ram_rejects_zero_or_unreasonably_large_allocations() {
        assert_eq!(GuestRam::new(0, 0).err(), Some(GuestRamError::InvalidSize));
        assert_eq!(GuestRam::new(0, 1024 * 1024 * 1024 + 1).err(), Some(GuestRamError::InvalidSize));
    }

    #[test]
    fn empty_access_is_a_noop_only_inside_ram() {
        let ram = GuestRam::new(0x1000, 0x1000).unwrap();
        ram.validate_range(0x1800, 0).unwrap();
        assert_eq!(ram.validate_range(0x3000, 0), Err(GuestMemoryError::OutOfRange));
        let mut empty = [];
        assert_eq!(ram.read_bytes(0x3000, &mut empty), Err(GuestRamError::OutOfRange));
        assert_eq!(ram.write_bytes(0x3000, &empty), Err(GuestRamError::OutOfRange));
    }
}
