//! Minimal PCI configuration/BAR wrapper for the transport-neutral NVMe model.
//!
//! This is a software function model, not a PCI bus implementation. It models
//! the Type-0 configuration header, a 64-bit non-prefetchable BAR0, Memory Space
//! Enable and Bus Master Enable gating, then forwards BAR accesses to
//! `NvmeController`. Enumeration, ECAM/root-complex routing, MSI/MSI-X and real
//! Guest DMA translation remain separate work.

use crate::nvme::{NvmeController, NvmeError, BAR0_DOORBELL};

const CONFIG_SPACE_SIZE: usize = 256;
const CONFIG_VENDOR_DEVICE: u16 = 0x00;
const CONFIG_COMMAND: u16 = 0x04;
const CONFIG_CLASS_REVISION: u16 = 0x08;
const CONFIG_HEADER_TYPE: u16 = 0x0E;
const CONFIG_BAR0: u16 = 0x10;
const CONFIG_BAR1: u16 = 0x14;

const PCI_VENDOR_ID_EXPERIMENTAL: u16 = 0x1D1D;
const PCI_DEVICE_ID_JITARA_NVME: u16 = 0x0001;
const PCI_COMMAND_MEMORY: u16 = 1 << 1;
const PCI_COMMAND_BUS_MASTER: u16 = 1 << 2;
const PCI_COMMAND_SUPPORTED: u16 = PCI_COMMAND_MEMORY | PCI_COMMAND_BUS_MASTER;

/// The controller exposes registers through offset 0x100C (I/O CQ1 doorbell).
/// PCI BAR sizes are powers of two, so the smallest sufficient BAR is 8 KiB.
pub const NVME_BAR0_SIZE: u64 = 0x2000;
const NVME_BAR0_SIZE_MASK_LOW: u32 = 0xFFFF_E004; // 64-bit memory BAR, 8 KiB.
const NVME_BAR0_SIZE_MASK_HIGH: u32 = 0xFFFF_FFFF;
const NVME_BAR0_TYPE_FLAGS: u32 = 0x4; // Memory, 64-bit, non-prefetchable.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PciNvmeError {
    InvalidConfigAccess,
    MemorySpaceDisabled,
    BusMasterDisabled,
    BarUnassigned,
    BarAddressOutOfRange,
    Nvme(NvmeError),
}

impl From<NvmeError> for PciNvmeError {
    fn from(value: NvmeError) -> Self {
        Self::Nvme(value)
    }
}

/// Minimal PCI Type-0 NVMe function wrapper.
///
/// The vendor ID is an experimental placeholder, not an assigned PCI vendor
/// identifier. Do not ship it as a production hardware identity.
pub struct PciNvmeFunction {
    controller: NvmeController,
    config: [u8; CONFIG_SPACE_SIZE],
    bar0_probe_low: bool,
    bar0_probe_high: bool,
}

impl PciNvmeFunction {
    pub fn new(controller: NvmeController) -> Self {
        let mut config = [0u8; CONFIG_SPACE_SIZE];
        write_u16(&mut config, CONFIG_VENDOR_DEVICE as usize, PCI_VENDOR_ID_EXPERIMENTAL);
        write_u16(&mut config, CONFIG_VENDOR_DEVICE as usize + 2, PCI_DEVICE_ID_JITARA_NVME);
        // Revision ID = 0, ProgIF = 0x02 (NVM Express), Subclass = 0x08
        // (Non-Volatile Memory controller), Base class = 0x01 (Mass Storage).
        config[0x09] = 0x02;
        config[0x0A] = 0x08;
        config[0x0B] = 0x01;
        config[CONFIG_HEADER_TYPE as usize] = 0x00; // Type-0 endpoint.
        write_u16(&mut config, 0x2C, PCI_VENDOR_ID_EXPERIMENTAL);
        write_u16(&mut config, 0x2E, PCI_DEVICE_ID_JITARA_NVME);
        write_u32(&mut config, CONFIG_BAR0 as usize, NVME_BAR0_TYPE_FLAGS);
        config[0x3C] = crate::gicv3::NVME_INTX_GSI_BASE as u8;
        config[0x3D] = 1; // INTA# routed through the platform _PRT.
        Self {
            controller,
            config,
            bar0_probe_low: false,
            bar0_probe_high: false,
        }
    }

    /// Read 1-, 2- or 4-byte PCI configuration accesses.
    pub fn read_config(&self, offset: u16, width: u8) -> Result<u32, PciNvmeError> {
        let (start, end) = config_range(offset, width)?;
        if offset == CONFIG_BAR0 && width == 4 && self.bar0_probe_low {
            return Ok(NVME_BAR0_SIZE_MASK_LOW);
        }
        if offset == CONFIG_BAR1 && width == 4 && self.bar0_probe_high {
            return Ok(NVME_BAR0_SIZE_MASK_HIGH);
        }
        let mut bytes = [0u8; 4];
        bytes[..end - start].copy_from_slice(&self.config[start..end]);
        Ok(u32::from_le_bytes(bytes))
    }

    /// Write the writable Type-0 fields used by this prototype. Other standard
    /// header fields are read-only and writes to them are ignored.
    pub fn write_config(&mut self, offset: u16, width: u8, value: u32) -> Result<(), PciNvmeError> {
        let (start, end) = config_range(offset, width)?;
        if offset == CONFIG_COMMAND && (width == 2 || width == 4) {
            let requested = value as u16;
            let command = requested & PCI_COMMAND_SUPPORTED;
            write_u16(&mut self.config, CONFIG_COMMAND as usize, command);
            return Ok(());
        }
        if offset == CONFIG_BAR0 && width == 4 {
            if value == u32::MAX {
                self.bar0_probe_low = true;
            } else {
                self.bar0_probe_low = false;
                let address = value & 0xFFFF_E000;
                write_u32(&mut self.config, CONFIG_BAR0 as usize, address | NVME_BAR0_TYPE_FLAGS);
            }
            return Ok(());
        }
        if offset == CONFIG_BAR1 && width == 4 {
            if value == u32::MAX {
                self.bar0_probe_high = true;
            } else {
                self.bar0_probe_high = false;
                write_u32(&mut self.config, CONFIG_BAR1 as usize, value);
            }
            return Ok(());
        }
        // Reject partial BAR writes: they can otherwise produce transient
        // misconfigured 64-bit addresses which are hard to reason about.
        if (start..end).any(|byte| (CONFIG_BAR0 as usize..CONFIG_BAR1 as usize + 4).contains(&byte)) {
            return Err(PciNvmeError::InvalidConfigAccess);
        }
        // Status and the rest of the header are read-only in this model.
        Ok(())
    }

    pub fn bar0_base(&self) -> u64 {
        let low = read_u32(&self.config, CONFIG_BAR0 as usize) & 0xFFFF_E000;
        let high = read_u32(&self.config, CONFIG_BAR1 as usize);
        (u64::from(high) << 32) | u64::from(low)
    }

    pub fn read_bar0(&self, guest_address: u64, width: u8) -> Result<u64, PciNvmeError> {
        if !self.memory_space_enabled() {
            return Err(PciNvmeError::MemorySpaceDisabled);
        }
        let offset = self.bar_offset(guest_address, width)?;
        Ok(self.controller.read_mmio(offset, width)? )
    }

    pub fn write_bar0(&mut self, guest_address: u64, width: u8, value: u64) -> Result<(), PciNvmeError> {
        if !self.memory_space_enabled() {
            return Err(PciNvmeError::MemorySpaceDisabled);
        }
        let offset = self.bar_offset(guest_address, width)?;
        // Doorbells cause the controller to DMA command and completion queues.
        // PCI Bus Master Enable must therefore be set before a doorbell write.
        if offset >= BAR0_DOORBELL && !self.bus_master_enabled() {
            return Err(PciNvmeError::BusMasterDisabled);
        }
        self.controller.write_mmio(offset, width, value)?;
        Ok(())
    }

    pub fn memory_space_enabled(&self) -> bool {
        read_u16(&self.config, CONFIG_COMMAND as usize) & PCI_COMMAND_MEMORY != 0
    }

    pub fn bus_master_enabled(&self) -> bool {
        read_u16(&self.config, CONFIG_COMMAND as usize) & PCI_COMMAND_BUS_MASTER != 0
    }

    fn bar_offset(&self, guest_address: u64, width: u8) -> Result<u64, PciNvmeError> {
        if !matches!(width, 4 | 8) {
            return Err(PciNvmeError::InvalidConfigAccess);
        }
        if self.bar0_base() == 0 {
            return Err(PciNvmeError::BarUnassigned);
        }
        let base = self.bar0_base();
        let end = guest_address.checked_add(u64::from(width)).ok_or(PciNvmeError::BarAddressOutOfRange)?;
        let bar_end = base.checked_add(NVME_BAR0_SIZE).ok_or(PciNvmeError::BarAddressOutOfRange)?;
        if guest_address < base || end > bar_end {
            return Err(PciNvmeError::BarAddressOutOfRange);
        }
        Ok(guest_address - base)
    }
}

fn config_range(offset: u16, width: u8) -> Result<(usize, usize), PciNvmeError> {
    if !matches!(width, 1 | 2 | 4) || (width > 1 && offset % u16::from(width) != 0) {
        return Err(PciNvmeError::InvalidConfigAccess);
    }
    let start = usize::from(offset);
    let end = start.checked_add(usize::from(width)).ok_or(PciNvmeError::InvalidConfigAccess)?;
    if end > CONFIG_SPACE_SIZE {
        return Err(PciNvmeError::InvalidConfigAccess);
    }
    Ok((start, end))
}

fn write_u16(bytes: &mut [u8], offset: usize, value: u16) {
    bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}

fn write_u32(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn read_u16(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
}

fn read_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([bytes[offset], bytes[offset + 1], bytes[offset + 2], bytes[offset + 3]])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::block_device::{BlockDevice, BlockError, BlockGeometry};
    use crate::nvme::{LinearGuestMemory, BAR0_CAP};
    use std::sync::{Arc, Mutex};

    struct TestDisk(Mutex<Vec<u8>>);
    impl BlockDevice for TestDisk {
        fn geometry(&self) -> BlockGeometry {
            let data = self.0.lock().unwrap();
            let capacity_bytes = data.len() as u64;
            BlockGeometry { capacity_bytes, sector_size: 512, sector_count: capacity_bytes / 512, writable: true }
        }
        fn read_sectors(&self, lba: u64, output: &mut [u8]) -> Result<(), BlockError> {
            let start = usize::try_from(lba.checked_mul(512).ok_or(BlockError::OffsetOverflow)?).map_err(|_| BlockError::OffsetOverflow)?;
            let end = start.checked_add(output.len()).ok_or(BlockError::OffsetOverflow)?;
            let data = self.0.lock().unwrap();
            if end > data.len() { return Err(BlockError::OutOfRange); }
            output.copy_from_slice(&data[start..end]);
            Ok(())
        }
        fn write_sectors(&self, lba: u64, input: &[u8]) -> Result<(), BlockError> {
            let start = usize::try_from(lba.checked_mul(512).ok_or(BlockError::OffsetOverflow)?).map_err(|_| BlockError::OffsetOverflow)?;
            let end = start.checked_add(input.len()).ok_or(BlockError::OffsetOverflow)?;
            let mut data = self.0.lock().unwrap();
            if end > data.len() { return Err(BlockError::OutOfRange); }
            data[start..end].copy_from_slice(input);
            Ok(())
        }
        fn flush(&self) -> Result<(), BlockError> { Ok(()) }
    }

    fn function() -> PciNvmeFunction {
        let memory = Arc::new(LinearGuestMemory::new(2 * 1024 * 1024).unwrap());
        let disk = Arc::new(TestDisk(Mutex::new(vec![0xA5; 1024 * 1024])));
        PciNvmeFunction::new(NvmeController::new(memory, disk, None))
    }

    fn assign_bar_and_enable(function: &mut PciNvmeFunction) {
        function.write_config(CONFIG_BAR0, 4, 0xF000_0004).unwrap();
        function.write_config(CONFIG_BAR1, 4, 0).unwrap();
        function.write_config(CONFIG_COMMAND, 2, u32::from(PCI_COMMAND_MEMORY | PCI_COMMAND_BUS_MASTER)).unwrap();
    }

    #[test]
    fn pci_interrupt_line_matches_acpi_prt_nvme_gsi() {
        let device = function();
        assert_eq!(device.read_config(0x3C, 1).unwrap(), crate::gicv3::NVME_INTX_GSI_BASE);
        assert_eq!(device.read_config(0x3D, 1).unwrap(), 1);
    }

    #[test]
    fn configuration_header_identifies_nvme_mass_storage_function() {
        let function = function();
        assert_eq!(function.read_config(0, 4).unwrap() & 0xFFFF, u32::from(PCI_VENDOR_ID_EXPERIMENTAL));
        assert_eq!(function.read_config(0, 4).unwrap() >> 16, u32::from(PCI_DEVICE_ID_JITARA_NVME));
        assert_eq!(function.read_config(CONFIG_CLASS_REVISION, 4).unwrap(), 0x0108_0200);
        assert_eq!(function.read_config(CONFIG_HEADER_TYPE, 1).unwrap(), 0);
    }

    #[test]
    fn bar0_sizing_reports_eight_kibibyte_64_bit_memory_bar() {
        let mut function = function();
        function.write_config(CONFIG_BAR0, 4, u32::MAX).unwrap();
        function.write_config(CONFIG_BAR1, 4, u32::MAX).unwrap();
        assert_eq!(function.read_config(CONFIG_BAR0, 4).unwrap(), NVME_BAR0_SIZE_MASK_LOW);
        assert_eq!(function.read_config(CONFIG_BAR1, 4).unwrap(), NVME_BAR0_SIZE_MASK_HIGH);
    }

    #[test]
    fn bar0_requires_memory_space_enable_and_valid_mapping() {
        let mut function = function();
        function.write_config(CONFIG_BAR0, 4, 0xF000_0004).unwrap();
        assert_eq!(function.read_bar0(0xF000_0000 + BAR0_CAP, 8), Err(PciNvmeError::MemorySpaceDisabled));
        function.write_config(CONFIG_COMMAND, 2, u32::from(PCI_COMMAND_MEMORY)).unwrap();
        assert!(function.read_bar0(0xF000_0000 + BAR0_CAP, 8).is_ok());
        assert_eq!(function.read_bar0(0xF000_2000, 4), Err(PciNvmeError::BarAddressOutOfRange));
    }

    #[test]
    fn doorbell_requires_pci_bus_master_enable() {
        let mut function = function();
        assign_bar_and_enable(&mut function);
        assert_eq!(function.write_bar0(0xF000_0000 + BAR0_DOORBELL, 4, 1), Err(PciNvmeError::Nvme(NvmeError::ControllerDisabled)));
        function.write_config(CONFIG_COMMAND, 2, u32::from(PCI_COMMAND_MEMORY)).unwrap();
        assert_eq!(function.write_bar0(0xF000_1000, 4, 1), Err(PciNvmeError::BusMasterDisabled));
    }

    #[test]
    fn bar_access_routes_registers_to_nvme_controller() {
        let mut function = function();
        assign_bar_and_enable(&mut function);
        function.write_bar0(0xF000_0000 + crate::nvme::BAR0_AQA, 4, 7 | (7 << 16)).unwrap();
        function.write_bar0(0xF000_0000 + crate::nvme::BAR0_ASQ, 8, 0x1000).unwrap();
        function.write_bar0(0xF000_0000 + crate::nvme::BAR0_ACQ, 8, 0x2000).unwrap();
        function.write_bar0(0xF000_0000 + crate::nvme::BAR0_CC, 4, 1 | (6 << 16) | (4 << 20)).unwrap();
        assert_eq!(function.read_bar0(0xF000_0000 + crate::nvme::BAR0_CSTS, 4).unwrap() & 1, 1);
    }
}
