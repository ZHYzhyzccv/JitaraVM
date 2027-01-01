//! Minimal Guest physical bus with ECAM configuration routing and BAR MMIO.
//!
//! The current root complex exposes one PCI bus (bus 0), an NVMe endpoint at
//! device 1 and (for the default machine) a modern VirtIO-Net endpoint at
//! device 2. ECAM, both BAR windows and CPU/DMA GuestRam share one address map.
//! DMA is GPA-to-RAM only; Guest VA translation and IOMMU are not implemented.

use crate::guest_memory::GuestRam;
use crate::gicv3::{GicError, GicV3, GICD_BASE, GICD_SIZE, GICR_BASE, GICR_SIZE};
use crate::pci_nvme::{PciNvmeError, PciNvmeFunction};
use crate::virtio_net::{VirtioNetError, VirtioNetPciFunction, VIRTIO_NET_BAR0_SIZE, VIRTIO_NET_PCI_DEVICE};
use std::sync::{Arc, Mutex};

pub const GUEST_ECAM_BASE: u64 = 0xE000_0000;
pub const GUEST_ECAM_SIZE: u64 = 0x0010_0000; // Bus 0 only.
pub const GUEST_NVME_BAR0_BASE: u64 = 0xF000_0000;
pub const GUEST_NVME_BUS: u8 = 0;
pub const GUEST_NVME_DEVICE: u8 = 1;
pub const GUEST_NVME_FUNCTION: u8 = 0;
pub const GUEST_VIRTIO_NET_BAR0_BASE: u64 = crate::virtio_net::VIRTIO_NET_BAR0_BASE;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuestBusError {
    InvalidWidth,
    AddressOverflow,
    UnmappedAddress,
    Pci(PciNvmeError),
    Ram,
    AddressMapConflict,
    UnsupportedBarMapping,
    Gic(GicError),
    VirtioNet(VirtioNetError),
}

impl From<PciNvmeError> for GuestBusError {
    fn from(value: PciNvmeError) -> Self { Self::Pci(value) }
}

impl From<GicError> for GuestBusError {
    fn from(value: GicError) -> Self { Self::Gic(value) }
}

impl From<VirtioNetError> for GuestBusError {
    fn from(value: VirtioNetError) -> Self { Self::VirtioNet(value) }
}

pub struct GuestPciRootComplex {
    nvme: PciNvmeFunction,
    virtio_net: Option<VirtioNetPciFunction>,
}

impl GuestPciRootComplex {
    pub fn new(nvme: PciNvmeFunction) -> Self {
        Self { nvme, virtio_net: None }
    }

    pub fn new_with_virtio_net(nvme: PciNvmeFunction, virtio_net: VirtioNetPciFunction) -> Self {
        Self { nvme, virtio_net: Some(virtio_net) }
    }

    pub fn has_virtio_net(&self) -> bool { self.virtio_net.is_some() }

    pub fn read_ecam(&self, address: u64, width: u8) -> Result<u64, GuestBusError> {
        let relative = self.ecam_offset(address, width)?;
        let bus = ((relative >> 20) & 0xFF) as u8;
        let device = ((relative >> 15) & 0x1F) as u8;
        let function = ((relative >> 12) & 0x07) as u8;
        let register = (relative & 0x0FFF) as u16;

        if bus != GUEST_NVME_BUS || function != GUEST_NVME_FUNCTION || u32::from(register) + u32::from(width) > 256 {
            return Ok(all_ones(width)?);
        }
        match device {
            GUEST_NVME_DEVICE => self.nvme.read_config(register, width).map(u64::from).map_err(Into::into),
            VIRTIO_NET_PCI_DEVICE => match &self.virtio_net {
                Some(function) => function.read_config(register, width).map(u64::from).map_err(Into::into),
                None => Ok(all_ones(width)?),
            },
            _ => Ok(all_ones(width)?),
        }
    }

    pub fn write_ecam(&mut self, address: u64, width: u8, value: u64) -> Result<(), GuestBusError> {
        let relative = self.ecam_offset(address, width)?;
        if value > width_mask(width)? {
            return Err(GuestBusError::InvalidWidth);
        }
        let bus = ((relative >> 20) & 0xFF) as u8;
        let device = ((relative >> 15) & 0x1F) as u8;
        let function = ((relative >> 12) & 0x07) as u8;
        let register = (relative & 0x0FFF) as u16;
        if bus != GUEST_NVME_BUS || function != GUEST_NVME_FUNCTION
            || u32::from(register) + u32::from(width) > 256
        {
            return Ok(()); // Writes to absent functions/out-of-range config bytes are ignored.
        }
        match device {
            GUEST_NVME_DEVICE => {
                if register == 0x10 && width == 4 && value != u32::MAX
                    && (value & 0xFFFF_E000) != GUEST_NVME_BAR0_BASE
                { return Err(GuestBusError::UnsupportedBarMapping); }
                if register == 0x14 && width == 4 && value != u32::MAX && value != 0 {
                    return Err(GuestBusError::UnsupportedBarMapping);
                }
                self.nvme.write_config(register, width, value as u32).map_err(Into::into)
            }
            VIRTIO_NET_PCI_DEVICE => {
                let Some(function) = &mut self.virtio_net else { return Ok(()); };
                if register == 0x10 && width == 4 && value != u32::MAX
                    && (value & 0xFFFF_C000) != GUEST_VIRTIO_NET_BAR0_BASE
                { return Err(GuestBusError::UnsupportedBarMapping); }
                if register == 0x14 && width == 4 && value != u32::MAX && value != 0 {
                    return Err(GuestBusError::UnsupportedBarMapping);
                }
                function.write_config(register, width, value as u32).map_err(Into::into)
            }
            _ => Ok(()),
        }
    }

    pub fn handles_mmio(&self, address: u64, length: usize) -> bool {
        if length == 0 { return false; }
        let Some(end) = address.checked_add(length as u64) else { return false; };
        let base = self.nvme.bar0_base();
        if base != 0 && base.checked_add(crate::pci_nvme::NVME_BAR0_SIZE).is_some_and(|bar_end| address >= base && end <= bar_end) {
            return true;
        }
        self.virtio_net.as_ref().is_some_and(|function| function.handles_mmio(address, length))
    }

    pub fn overlaps_mmio(&self, address: u64, length: usize) -> bool {
        if length == 0 { return false; }
        let Some(end) = address.checked_add(length as u64) else { return true; };
        let base = self.nvme.bar0_base();
        if base != 0 && base.checked_add(crate::pci_nvme::NVME_BAR0_SIZE).is_some_and(|bar_end| address < bar_end && base < end) {
            return true;
        }
        self.virtio_net.as_ref().is_some_and(|function| function.overlaps_mmio(address, length))
    }

    pub fn read_mmio(&mut self, address: u64, width: u8) -> Result<u64, GuestBusError> {
        if !self.handles_mmio(address, usize::from(width)) {
            return Err(GuestBusError::UnmappedAddress);
        }
        if self.nvme.bar0_base() != 0 && address >= self.nvme.bar0_base()
            && address < self.nvme.bar0_base() + crate::pci_nvme::NVME_BAR0_SIZE
        { return self.nvme.read_bar0(address, width).map(u64::from).map_err(Into::into); }
        self.virtio_net.as_mut().ok_or(GuestBusError::UnmappedAddress)?
            .read_bar0(address, width).map_err(Into::into)
    }

    pub fn write_mmio(&mut self, address: u64, width: u8, value: u64) -> Result<(), GuestBusError> {
        if !self.handles_mmio(address, usize::from(width)) {
            return Err(GuestBusError::UnmappedAddress);
        }
        if self.nvme.bar0_base() != 0 && address >= self.nvme.bar0_base()
            && address < self.nvme.bar0_base() + crate::pci_nvme::NVME_BAR0_SIZE
        { return self.nvme.write_bar0(address, width, value as u32).map_err(Into::into); }
        self.virtio_net.as_mut().ok_or(GuestBusError::UnmappedAddress)?
            .write_bar0(address, width, value).map_err(Into::into)
    }

    fn ecam_offset(&self, address: u64, width: u8) -> Result<u64, GuestBusError> {
        if !matches!(width, 1 | 2 | 4) || (width > 1 && address % u64::from(width) != 0) {
            return Err(GuestBusError::InvalidWidth);
        }
        let relative = address.checked_sub(GUEST_ECAM_BASE).ok_or(GuestBusError::UnmappedAddress)?;
        let end = relative.checked_add(u64::from(width)).ok_or(GuestBusError::AddressOverflow)?;
        if end > GUEST_ECAM_SIZE {
            return Err(GuestBusError::UnmappedAddress);
        }
        Ok(relative)
    }
}

/// Unified physical bus view. Normal RAM accesses and device MMIO share one
/// address decoder; device DMA receives only the `GuestRam` implementation and
/// therefore cannot accidentally DMA into ECAM or BAR windows.
pub struct GuestSystemBus {
    ram: Arc<GuestRam>,
    pci: Mutex<GuestPciRootComplex>,
    gic: Option<Arc<Mutex<GicV3>>>,
}

impl GuestSystemBus {
    pub fn new(ram: Arc<GuestRam>, pci: GuestPciRootComplex) -> Result<Self, GuestBusError> {
        Self::new_with_gic(ram, pci, None)
    }

    pub fn new_with_gic(
        ram: Arc<GuestRam>,
        pci: GuestPciRootComplex,
        gic: Option<Arc<Mutex<GicV3>>>,
    ) -> Result<Self, GuestBusError> {
        let mut reserved = vec![
            (GUEST_ECAM_BASE, GUEST_ECAM_SIZE),
            (GUEST_NVME_BAR0_BASE, crate::pci_nvme::NVME_BAR0_SIZE),
        ];
        if pci.has_virtio_net() {
            reserved.push((GUEST_VIRTIO_NET_BAR0_BASE, VIRTIO_NET_BAR0_SIZE));
        }
        if gic.is_some() {
            reserved.push((GICD_BASE, GICD_SIZE));
            reserved.push((GICR_BASE, GICR_SIZE));
        }
        if reserved.iter().any(|(base, size)| overlaps_range(ram.base_gpa(), ram.size(), *base, *size as usize)) {
            return Err(GuestBusError::AddressMapConflict);
        }
        Ok(Self { ram, pci: Mutex::new(pci), gic })
    }

    pub fn ram(&self) -> Arc<GuestRam> {
        self.ram.clone()
    }

    /// Read a page-table descriptor from normal guest RAM only. Translation
    /// table walks must never consume values from device MMIO registers.
    pub fn read_guest_ram_u64(&self, address: u64) -> Result<u64, GuestBusError> {
        let mut bytes = [0u8; 8];
        self.ram.read_bytes(address, &mut bytes).map_err(|_| GuestBusError::Ram)?;
        Ok(u64::from_le_bytes(bytes))
    }

    /// Guest system-register interface for the connected single-CPU GIC model.
    pub fn gic_read_sysreg(&self, key: u16) -> Option<u64> {
        let gic = self.gic.as_ref()?;
        gic.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).read_sysreg(key)
    }

    pub fn gic_write_sysreg(&self, key: u16, value: u64) -> bool {
        let Some(gic) = &self.gic else { return false; };
        gic.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).write_sysreg(key, value)
    }

    pub fn gic_sysreg_access_enabled(&self) -> bool {
        self.gic.as_ref().is_some_and(|gic| {
            gic.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).system_register_access_enabled()
        })
    }

    pub fn gic_has_pending(&self) -> bool {
        self.gic.as_ref().is_some_and(|gic| {
            gic.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).has_pending()
        })
    }

    pub fn gic_acknowledge(&self) -> Option<u32> {
        let gic = self.gic.as_ref()?;
        Some(gic.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).acknowledge())
    }

    pub fn gic_end_of_interrupt(&self, intid: u32) -> Result<(), GuestBusError> {
        let gic = self.gic.as_ref().ok_or(GuestBusError::UnmappedAddress)?;
        gic.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
            .end_of_interrupt(intid)
            .map_err(GuestBusError::Gic)
    }

    pub fn gic_raise_spi(&self, intid: u32) -> Result<(), GuestBusError> {
        let gic = self.gic.as_ref().ok_or(GuestBusError::UnmappedAddress)?;
        gic.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
            .raise_spi(intid)
            .map_err(GuestBusError::Gic)
    }

    pub fn gic_raise_ppi(&self, intid: u32) -> Result<(), GuestBusError> {
        let gic = self.gic.as_ref().ok_or(GuestBusError::UnmappedAddress)?;
        gic.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
            .raise_ppi(intid)
            .map_err(GuestBusError::Gic)
    }

    pub fn gic_set_ppi_line(&self, intid: u32, asserted: bool) -> Result<(), GuestBusError> {
        let gic = self.gic.as_ref().ok_or(GuestBusError::UnmappedAddress)?;
        gic.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
            .set_ppi_line(intid, asserted)
            .map_err(GuestBusError::Gic)
    }

    pub fn read_physical(&self, address: u64, output: &mut [u8]) -> Result<(), GuestBusError> {
        if output.is_empty() { return Err(GuestBusError::InvalidWidth); }
        if self.ram.contains_range(address, output.len()) {
            return self.ram.read_bytes(address, output).map_err(|_| GuestBusError::Ram);
        }
        if output.len() > 8 {
            return Err(GuestBusError::InvalidWidth);
        }
        let mut scalar = [0u8; 8];
        if let Some(gic) = &self.gic {
            let mut controller = gic.lock().unwrap_or_else(|p| p.into_inner());
            let end = address.checked_add(output.len() as u64);
            let offset = address.checked_sub(GICD_BASE);
            if let Some(offset) = offset.filter(|_| address >= GICD_BASE && end.is_some_and(|end| end <= GICD_BASE + GICD_SIZE)) {
                let value = controller.read_distributor(offset, output.len() as u8)?;
                scalar[..output.len()].copy_from_slice(&value.to_le_bytes()[..output.len()]);
                output.copy_from_slice(&scalar[..output.len()]);
                return Ok(());
            }
            let end = address.checked_add(output.len() as u64);
            let offset = address.checked_sub(GICR_BASE);
            if let Some(offset) = offset.filter(|_| address >= GICR_BASE && end.is_some_and(|end| end <= GICR_BASE + GICR_SIZE)) {
                let value = controller.read_redistributor(offset, output.len() as u8)?;
                scalar[..output.len()].copy_from_slice(&value.to_le_bytes()[..output.len()]);
                output.copy_from_slice(&scalar[..output.len()]);
                return Ok(());
            }
        }
        if overlaps_range(address, output.len(), GUEST_ECAM_BASE, GUEST_ECAM_SIZE) {
            let value = self.pci.lock().unwrap_or_else(|p| p.into_inner()).read_ecam(address, output.len() as u8)?;
            scalar[..output.len()].copy_from_slice(&value.to_le_bytes()[..output.len()]);
        } else {
            let mut pci = self.pci.lock().unwrap_or_else(|p| p.into_inner());
            if !pci.handles_mmio(address, output.len()) {
                return Err(GuestBusError::UnmappedAddress);
            }
            let value = pci.read_mmio(address, output.len() as u8)?;
            scalar[..output.len()].copy_from_slice(&value.to_le_bytes()[..output.len()]);
        }
        output.copy_from_slice(&scalar[..output.len()]);
        Ok(())
    }

    pub fn write_physical(&self, address: u64, input: &[u8]) -> Result<(), GuestBusError> {
        if input.is_empty() { return Err(GuestBusError::InvalidWidth); }
        if self.ram.contains_range(address, input.len()) {
            return self.ram.write_bytes(address, input).map_err(|_| GuestBusError::Ram);
        }
        if input.len() > 8 { return Err(GuestBusError::InvalidWidth); }
        if let Some(gic) = &self.gic {
            let mut controller = gic.lock().unwrap_or_else(|p| p.into_inner());
            if address >= GICD_BASE && address.checked_add(input.len() as u64).is_some_and(|end| end <= GICD_BASE + GICD_SIZE) {
                let mut scalar = [0u8; 8];
                scalar[..input.len()].copy_from_slice(input);
                return controller.write_distributor(address - GICD_BASE, input.len() as u8, u64::from_le_bytes(scalar)).map_err(Into::into);
            }
            if address >= GICR_BASE && address.checked_add(input.len() as u64).is_some_and(|end| end <= GICR_BASE + GICR_SIZE) {
                let mut scalar = [0u8; 8];
                scalar[..input.len()].copy_from_slice(input);
                return controller.write_redistributor(address - GICR_BASE, input.len() as u8, u64::from_le_bytes(scalar)).map_err(Into::into);
            }
        }
        let mut scalar = [0u8; 8];
        if input.len() > scalar.len() { return Err(GuestBusError::InvalidWidth); }
        scalar[..input.len()].copy_from_slice(input);
        let value = u64::from_le_bytes(scalar);
        let mut pci = self.pci.lock().unwrap_or_else(|p| p.into_inner());
        if overlaps_range(address, input.len(), GUEST_ECAM_BASE, GUEST_ECAM_SIZE) {
            pci.write_ecam(address, input.len() as u8, value)
        } else if pci.handles_mmio(address, input.len()) {
            pci.write_mmio(address, input.len() as u8, value)
        } else if pci.overlaps_mmio(address, input.len()) {
            Err(GuestBusError::UnmappedAddress)
        } else {
            Err(GuestBusError::UnmappedAddress)
        }
    }

    pub fn read_u32(&self, address: u64) -> Result<u32, GuestBusError> {
        let mut bytes = [0u8; 4];
        self.read_physical(address, &mut bytes)?;
        Ok(u32::from_le_bytes(bytes))
    }

    pub fn read_u64(&self, address: u64) -> Result<u64, GuestBusError> {
        let mut bytes = [0u8; 8];
        self.read_physical(address, &mut bytes)?;
        Ok(u64::from_le_bytes(bytes))
    }

    pub fn write_u8(&self, address: u64, value: u8) -> Result<(), GuestBusError> {
        self.write_physical(address, &[value])
    }

    pub fn read_u8(&self, address: u64) -> Result<u8, GuestBusError> {
        let mut byte = [0u8; 1];
        self.read_physical(address, &mut byte)?;
        Ok(byte[0])
    }

    pub fn write_u16(&self, address: u64, value: u16) -> Result<(), GuestBusError> {
        self.write_physical(address, &value.to_le_bytes())
    }

    pub fn write_u32(&self, address: u64, value: u32) -> Result<(), GuestBusError> {
        self.write_physical(address, &value.to_le_bytes())
    }

    pub fn write_u64(&self, address: u64, value: u64) -> Result<(), GuestBusError> {
        self.write_physical(address, &value.to_le_bytes())
    }
}

fn overlaps_range(address: u64, length: usize, base: u64, size: u64) -> bool {
    let Some(end) = address.checked_add(length as u64) else { return true; };
    let Some(range_end) = base.checked_add(size) else { return true; };
    address < range_end && base < end
}

fn width_mask(width: u8) -> Result<u64, GuestBusError> {
    match width {
        1 => Ok(u8::MAX as u64),
        2 => Ok(u16::MAX as u64),
        4 => Ok(u32::MAX as u64),
        _ => Err(GuestBusError::InvalidWidth),
    }
}

fn all_ones(width: u8) -> Result<u64, GuestBusError> {
    width_mask(width)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::block_device::{BlockDevice, BlockError, BlockGeometry};
    use crate::nvme::NvmeController;
    use std::sync::Mutex;

    struct TestDisk(Mutex<Vec<u8>>);
    impl BlockDevice for TestDisk {
        fn geometry(&self) -> BlockGeometry {
            let bytes = self.0.lock().unwrap();
            BlockGeometry { capacity_bytes: bytes.len() as u64, sector_size: 512, sector_count: bytes.len() as u64 / 512, writable: true }
        }
        fn read_sectors(&self, lba: u64, output: &mut [u8]) -> Result<(), BlockError> {
            let start = usize::try_from(lba.checked_mul(512).ok_or(BlockError::OffsetOverflow)?).map_err(|_| BlockError::OffsetOverflow)?;
            let end = start.checked_add(output.len()).ok_or(BlockError::OffsetOverflow)?;
            let bytes = self.0.lock().unwrap();
            if end > bytes.len() { return Err(BlockError::OutOfRange); }
            output.copy_from_slice(&bytes[start..end]); Ok(())
        }
        fn write_sectors(&self, lba: u64, input: &[u8]) -> Result<(), BlockError> {
            let start = usize::try_from(lba.checked_mul(512).ok_or(BlockError::OffsetOverflow)?).map_err(|_| BlockError::OffsetOverflow)?;
            let end = start.checked_add(input.len()).ok_or(BlockError::OffsetOverflow)?;
            let mut bytes = self.0.lock().unwrap();
            if end > bytes.len() { return Err(BlockError::OutOfRange); }
            bytes[start..end].copy_from_slice(input); Ok(())
        }
        fn flush(&self) -> Result<(), BlockError> { Ok(()) }
    }

    fn bus() -> GuestSystemBus {
        let ram = Arc::new(GuestRam::new(0, 2 * 1024 * 1024).unwrap());
        let disk = Arc::new(TestDisk(Mutex::new(vec![0x5A; 1024 * 1024])));
        let controller = NvmeController::new(ram.clone(), disk, None);
        let function = PciNvmeFunction::new(controller);
        GuestSystemBus::new(ram, GuestPciRootComplex::new(function)).unwrap()
    }

    fn config_address(device: u8, function: u8, register: u16) -> u64 {
        GUEST_ECAM_BASE + (u64::from(device) << 15) + (u64::from(function) << 12) + u64::from(register)
    }

    fn enable_nvme(bus: &GuestSystemBus) {
        bus.write_u32(config_address(1, 0, 0x10), (GUEST_NVME_BAR0_BASE as u32) | 0x4).unwrap();
        bus.write_u32(config_address(1, 0, 0x14), 0).unwrap();
        bus.write_u16(config_address(1, 0, 0x04), 0x0006).unwrap();
    }

    fn bus_with_virtio() -> GuestSystemBus {
        let ram = Arc::new(GuestRam::new(0, 2 * 1024 * 1024).unwrap());
        let disk = Arc::new(TestDisk(Mutex::new(vec![0x5A; 1024 * 1024])));
        let nvme = PciNvmeFunction::new(NvmeController::new(ram.clone(), disk, None));
        let virtio = VirtioNetPciFunction::new(
            ram.clone(), None, Arc::new(crate::virtio_net::OfflineVirtioNetBackend),
        );
        GuestSystemBus::new(ram, GuestPciRootComplex::new_with_virtio_net(nvme, virtio)).unwrap()
    }

    #[test]
    fn default_virtio_net_endpoint_is_enumerable_and_bar0_routes() {
        let bus = bus_with_virtio();
        let id = bus.read_u32(config_address(VIRTIO_NET_PCI_DEVICE, 0, 0)).unwrap();
        assert_eq!(id & 0xFFFF, crate::virtio_net::VIRTIO_VENDOR_ID as u32);
        assert_eq!(id >> 16, crate::virtio_net::VIRTIO_NET_DEVICE_ID as u32);
        let class = bus.read_u32(config_address(VIRTIO_NET_PCI_DEVICE, 0, 8)).unwrap();
        assert_eq!(class >> 24, 0x02);
        bus.write_u32(config_address(VIRTIO_NET_PCI_DEVICE, 0, 0x10), GUEST_VIRTIO_NET_BAR0_BASE as u32 | 0x4).unwrap();
        bus.write_u32(config_address(VIRTIO_NET_PCI_DEVICE, 0, 0x14), 0).unwrap();
        bus.write_u16(config_address(VIRTIO_NET_PCI_DEVICE, 0, 0x04), 0x0006).unwrap();
        assert_eq!(bus.read_u32(GUEST_VIRTIO_NET_BAR0_BASE).unwrap(), 0);
        assert!(bus.read_physical(GUEST_VIRTIO_NET_BAR0_BASE + VIRTIO_NET_BAR0_SIZE, &mut [0u8; 4]).is_err());
    }

    #[test]
    fn guest_ram_cannot_overlap_reserved_ecam_or_nvme_bar_windows() {
        let ecam_overlap = Arc::new(GuestRam::new(GUEST_ECAM_BASE, 0x2000).unwrap());
        let disk = Arc::new(TestDisk(Mutex::new(vec![0; 1024 * 1024])));
        let controller = NvmeController::new(ecam_overlap.clone(), disk.clone(), None);
        let function = PciNvmeFunction::new(controller);
        assert_eq!(GuestSystemBus::new(ecam_overlap, GuestPciRootComplex::new(function)).err(), Some(GuestBusError::AddressMapConflict));

        let bar_overlap = Arc::new(GuestRam::new(GUEST_NVME_BAR0_BASE, 0x2000).unwrap());
        let controller = NvmeController::new(bar_overlap.clone(), disk, None);
        let function = PciNvmeFunction::new(controller);
        assert_eq!(GuestSystemBus::new(bar_overlap, GuestPciRootComplex::new(function)).err(), Some(GuestBusError::AddressMapConflict));
    }

    #[test]
    fn ecam_enumerates_nvme_endpoint_and_absent_functions() {
        let bus = bus();
        let id = bus.read_u32(config_address(1, 0, 0)).unwrap();
        assert_eq!(id & 0xFFFF, 0x1D1D);
        assert_eq!(id >> 16, 0x0001);
        assert_eq!(bus.read_u32(config_address(2, 0, 0)).unwrap(), u32::MAX);
        assert_eq!(bus.read_u32(config_address(1, 1, 0)).unwrap(), u32::MAX);
    }

    #[test]
    fn ecam_assigns_bar_and_enables_memory_and_bus_master() {
        let bus = bus();
        enable_nvme(&bus);
        let command = bus.read_u32(config_address(1, 0, 0x04)).unwrap() as u16;
        assert_eq!(command & 0x0006, 0x0006);
        assert_eq!(bus.read_u64(GUEST_NVME_BAR0_BASE).unwrap() & 0xFFFF, 63);
    }

    #[test]
    fn ecam_rejects_bar_assignment_that_conflicts_with_machine_map() {
        let bus = bus();
        let invalid_bar = config_address(1, 0, 0x10);
        assert!(bus.write_u32(invalid_bar, GUEST_ECAM_BASE as u32 | 0x4).is_err());
        assert_eq!(bus.read_u32(invalid_bar).unwrap() & 0xFFFF_E000, 0);
    }

    #[test]
    fn bar_mmio_routes_nvme_capability_register() {
        let bus = bus();
        enable_nvme(&bus);
        let cap = bus.read_u64(GUEST_NVME_BAR0_BASE).unwrap();
        assert_ne!(cap, 0);
        assert_eq!(bus.read_u32(GUEST_NVME_BAR0_BASE + 0x08).unwrap(), 0x0002_0000);
    }

    #[test]
    fn unmapped_physical_and_mmio_ranges_are_rejected() {
        let bus = bus();
        let mut bytes = [0u8; 4];
        assert_eq!(bus.read_physical(0x7000_0000, &mut bytes), Err(GuestBusError::UnmappedAddress));
        enable_nvme(&bus);
        assert_eq!(bus.read_physical(GUEST_NVME_BAR0_BASE + 0x2000, &mut bytes), Err(GuestBusError::UnmappedAddress));
    }

    #[test]
    fn dma_ram_and_cpu_bus_share_the_same_guest_ram() {
        let bus = bus();
        bus.write_physical(0x3000, &[0x12, 0x34, 0x56, 0x78]).unwrap();
        let mut dma_read = [0u8; 4];
        bus.ram().read_bytes(0x3000, &mut dma_read).unwrap();
        assert_eq!(dma_read, [0x12, 0x34, 0x56, 0x78]);
    }

    #[test]
    fn dma_memory_rejects_ecam_and_bar_windows() {
        let bus = bus();
        enable_nvme(&bus);
        let ram = bus.ram();
        assert!(ram.validate_range(GUEST_ECAM_BASE, 4).is_err());
        assert!(ram.validate_range(GUEST_NVME_BAR0_BASE, 4).is_err());
    }

    #[test]
    fn ecam_bar_nvme_prp_dma_and_raw_backend_form_one_path() {
        let disk = Arc::new(TestDisk(Mutex::new((0..1024 * 1024).map(|i| (i % 251) as u8).collect())));
        let report = crate::nvme::probe_block_device_through_nvme(disk).unwrap();
        assert!(report.contains("ECAM：Guest 物理地址"));
        assert!(report.contains("NVMe PRP → 共享 GuestRam"));
        assert!(report.contains("读取数据与后端逐字节一致"));
    }

    #[test]
    fn ecam_rejects_unaligned_and_out_of_window_accesses() {
        let bus = bus();
        let mut bytes = [0u8; 4];
        assert_eq!(bus.read_physical(config_address(1, 0, 0) + 1, &mut bytes), Err(GuestBusError::InvalidWidth));
        let mut tail = [0u8; 2];
        assert_eq!(bus.read_physical(config_address(1, 0, 0xFE), &mut tail), Ok(()));
        assert_eq!(tail, [0, 0]);
        assert_eq!(bus.write_physical(config_address(1, 0, 0xFE), &[0x12, 0x34]), Ok(()));
        assert_eq!(bus.read_physical(config_address(1, 0, 0xFE), &mut tail), Ok(()));
        assert_eq!(tail, [0, 0]);
        assert_eq!(bus.read_physical(GUEST_ECAM_BASE + GUEST_ECAM_SIZE, &mut bytes), Err(GuestBusError::UnmappedAddress));
    }
}
