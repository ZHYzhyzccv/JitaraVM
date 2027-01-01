//! Integrated single-vCPU ARM64 software machine bring-up path.
//!
//! This joins the Guest CPU interpreter subset, Stage-1 MMU, GuestSystemBus,
//! GICv3, Generic Timer, NVMe PCI function, Native BlockDevice and generated
//! ACPI tables. It is an executable platform model, not a UEFI firmware binary
//! or a Windows-ready machine: the JIT runner is not retargeted to this bus,
//! PCIe/GIC coverage is bounded, and EDK2 boot services, full ACPI namespace,
//! complete device compatibility and Windows boot hand-off are still pending.

use crate::block_device::BlockDevice;
use crate::firmware::{
    build_firmware_memory_layout, install_acpi_tables, AcpiPlatformConfig, AcpiTables,
    EfiMemoryDescriptor, FirmwareError, FirmwareMemoryLayout, UefiConfigurationTableEntry,
    ACPI_TABLES_OFFSET, ACPI_TABLES_RESERVED_SIZE,
};
use crate::gicv3::GicV3;
use crate::guest_bus::{GuestBusError, GuestPciRootComplex, GuestSystemBus};
use crate::guest_cpu::{GuestCpu, GuestCpuError, GuestCpuStop};
use crate::guest_memory::{GuestRam, GuestRamError};
use crate::nvme::{NvmeController, NvmeInterruptSink};
use crate::pci_nvme::PciNvmeFunction;
use crate::virtio_net::{OfflineVirtioNetBackend, VirtioNetPciFunction};
use std::sync::{Arc, Mutex};

pub const DEFAULT_GUEST_RAM_BASE: u64 = 0x4000_0000;
pub const DEFAULT_GUEST_RAM_SIZE: usize = 64 * 1024 * 1024;
pub const DEFAULT_ENTRY_OFFSET: u64 = 0x8000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MachineError {
    InvalidConfiguration,
    GuestRam(GuestRamError),
    Bus(GuestBusError),
    Firmware(FirmwareError),
}

impl From<GuestRamError> for MachineError {
    fn from(value: GuestRamError) -> Self { Self::GuestRam(value) }
}
impl From<GuestBusError> for MachineError {
    fn from(value: GuestBusError) -> Self { Self::Bus(value) }
}
impl From<FirmwareError> for MachineError {
    fn from(value: FirmwareError) -> Self { Self::Firmware(value) }
}


#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageControllerModel { Nvme }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetworkControllerModel { VirtioNet }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GraphicsControllerModel { Disabled }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MachineConfig {
    pub ram_base: u64,
    pub ram_size: usize,
    pub entry_pc: u64,
    pub initial_el: u8,
    /// Default system disk transport: NVMe PCI.
    pub storage_controller: StorageControllerModel,
    /// Default network transport: modern VirtIO-Net PCI.
    pub network_controller: NetworkControllerModel,
    /// GPU is intentionally disabled until the CPU/MMU/firmware/storage/network core is complete.
    pub graphics_controller: GraphicsControllerModel,
    pub acpi: AcpiPlatformConfig,
}

impl Default for MachineConfig {
    fn default() -> Self {
        Self {
            ram_base: DEFAULT_GUEST_RAM_BASE,
            ram_size: DEFAULT_GUEST_RAM_SIZE,
            entry_pc: DEFAULT_GUEST_RAM_BASE + DEFAULT_ENTRY_OFFSET,
            initial_el: 1,
            storage_controller: StorageControllerModel::Nvme,
            network_controller: NetworkControllerModel::VirtioNet,
            graphics_controller: GraphicsControllerModel::Disabled,
            acpi: AcpiPlatformConfig::default(),
        }
    }
}

pub struct GuestMachine {
    pub ram: Arc<GuestRam>,
    pub gic: Arc<Mutex<GicV3>>,
    pub bus: GuestSystemBus,
    pub cpu: GuestCpu,
    pub acpi: AcpiTables,
    /// Pre-boot memory classification for a future EFI_MEMORY_DESCRIPTOR map.
    /// This is not a live EFI System Table or Boot Services implementation.
    pub firmware_memory_layout: FirmwareMemoryLayout,
    pub config: MachineConfig,
}

impl GuestMachine {
    pub fn new(disk: Arc<dyn BlockDevice>, config: MachineConfig) -> Result<Self, MachineError> {
        // The current root complex/GIC/timer model has fixed apertures and a
        // single PE. Reject firmware descriptions that would advertise a
        // different topology from the devices actually wired into the bus.
        let platform_matches_runtime = config.acpi.gicd_base == crate::gicv3::GICD_BASE
            && config.acpi.gicr_base == crate::gicv3::GICR_BASE
            && config.acpi.gicr_size as u64 == crate::gicv3::GICR_SIZE
            && config.acpi.ecam_base == crate::guest_bus::GUEST_ECAM_BASE
            && config.acpi.pci_start_bus == 0
            && config.acpi.pci_end_bus == 0
            && config.acpi.mpidr == 0xC000_0000
            && config.acpi.non_secure_el1_timer_gsiv == crate::guest_timer::PHYSICAL_TIMER_PPI
            && config.acpi.virtual_el1_timer_gsiv == crate::guest_timer::VIRTUAL_TIMER_PPI;
        if config.ram_size < 0x20_000
            || config.initial_el > 1
            || config.storage_controller != StorageControllerModel::Nvme
            || config.network_controller != NetworkControllerModel::VirtioNet
            || config.graphics_controller != GraphicsControllerModel::Disabled
            || config.entry_pc & 3 != 0
            || !platform_matches_runtime
        {
            return Err(MachineError::InvalidConfiguration);
        }
        let ram = Arc::new(GuestRam::new(config.ram_base, config.ram_size)?);
        let entry_end = config.entry_pc.checked_add(4).ok_or(MachineError::InvalidConfiguration)?;
        let acpi_start = config.ram_base.checked_add(ACPI_TABLES_OFFSET)
            .ok_or(MachineError::InvalidConfiguration)?;
        let acpi_end = acpi_start.checked_add(ACPI_TABLES_RESERVED_SIZE)
            .ok_or(MachineError::InvalidConfiguration)?;
        let entry_overlaps_acpi = config.entry_pc < acpi_end && acpi_start < entry_end;
        if !ram.contains_range(config.entry_pc, 4) || entry_overlaps_acpi {
            // The initial PC must refer to executable guest RAM, never the
            // reserved firmware-table window that the platform writes later.
            return Err(MachineError::InvalidConfiguration);
        }

        let gic = Arc::new(Mutex::new(GicV3::new()));
        let interrupt_sink: Arc<dyn NvmeInterruptSink> = gic.clone();
        let dma_memory: Arc<dyn crate::nvme::GuestPhysicalMemory> = ram.clone();
        let nvme = NvmeController::new(dma_memory, disk, Some(interrupt_sink));
        let virtio_net = VirtioNetPciFunction::new(
            ram.clone(),
            Some(gic.clone()),
            Arc::new(OfflineVirtioNetBackend),
        );
        let pci = GuestPciRootComplex::new_with_virtio_net(PciNvmeFunction::new(nvme), virtio_net);
        let bus = GuestSystemBus::new_with_gic(ram.clone(), pci, Some(gic.clone()))?;
        let acpi = install_acpi_tables(&ram, config.acpi)?;
        let firmware_memory_layout = build_firmware_memory_layout(
            config.ram_base, config.ram_size, acpi, config.acpi,
        )?;

        let mut cpu = GuestCpu::new(config.entry_pc, config.initial_el);
        cpu.psci_use_hvc = config.acpi.psci_use_hvc;
        cpu.core.sysregs.insert(0xC000, 0x410F_D034); // MIDR_EL1 model identity.
        cpu.core.sysregs.insert(0xC005, 0xC000_0000); // MPIDR_EL1: uniprocessor, Aff0=0.
        cpu.core.sysregs.insert(0xC600, config.entry_pc & !0x7FF); // Safe default vector base.

        Ok(Self { ram, gic, bus, cpu, acpi, firmware_memory_layout, config })
    }

    pub fn step(&mut self) -> Result<GuestCpuStop, GuestCpuError> {
        self.cpu.step(&self.bus)
    }

    pub fn run(&mut self, max_steps: u64) -> Result<GuestCpuStop, GuestCpuError> {
        self.cpu.run(&self.bus, max_steps)
    }

    /// Physical RAM access for firmware loading and test harnesses. This does
    /// not bypass the CPU's virtual-address translation during guest execution.
    pub fn load_guest_physical(&self, gpa: u64, bytes: &[u8]) -> Result<(), GuestRamError> {
        self.ram.write_bytes(gpa, bytes)
    }

    pub fn acpi_rsdp_gpa(&self) -> u64 { self.acpi.rsdp_gpa }

    /// Metadata the eventual EFI System Table must publish in its ACPI 2.0
    /// configuration table. The current bring-up machine does not implement
    /// EFI Boot Services or an actual EFI_SYSTEM_TABLE binary.
    pub fn uefi_acpi_configuration_table_entry(&self) -> UefiConfigurationTableEntry {
        self.acpi.uefi_config_table_entry()
    }

    /// Return the EFI_MEMORY_DESCRIPTOR records the future firmware layer
    /// should expose. This is data preparation only; no EFI Boot Services are
    /// implemented by the current software machine.
    pub fn uefi_memory_descriptors(&self) -> Result<Vec<EfiMemoryDescriptor>, FirmwareError> {
        self.firmware_memory_layout.to_efi_memory_descriptors()
    }
}

/// Build NVMe Admin Create I/O Completion Queue with explicit CDW10/CDW11
/// layout. Command dwords start at byte 40: CDW10=QID|QSIZE, CDW11=PC|IEN|IV.
fn build_create_io_cq_command(cid: u16, qid: u16, entries: u16, queue_gpa: u64) -> [u8; 64] {
    let mut command = [0u8; 64];
    command[0] = 0x05;
    command[2..4].copy_from_slice(&cid.to_le_bytes());
    command[24..32].copy_from_slice(&queue_gpa.to_le_bytes());
    let cdw10 = (u32::from(entries.saturating_sub(1)) << 16) | u32::from(qid);
    let cdw11 = 0x3; // PC=1, IEN=1, IV=0 (only vector zero is wired).
    command[40..44].copy_from_slice(&cdw10.to_le_bytes());
    command[44..48].copy_from_slice(&cdw11.to_le_bytes());
    command
}

/// Build NVMe Admin Create I/O Submission Queue. CDW10 carries QID/QSIZE;
/// CDW11 carries CQID in the high 16 bits and PC in bit 0; CDW12 is zero.
fn build_create_io_sq_command(cid: u16, qid: u16, entries: u16, queue_gpa: u64, cqid: u16) -> [u8; 64] {
    let mut command = [0u8; 64];
    command[0] = 0x01;
    command[2..4].copy_from_slice(&cid.to_le_bytes());
    command[24..32].copy_from_slice(&queue_gpa.to_le_bytes());
    let cdw10 = (u32::from(entries.saturating_sub(1)) << 16) | u32::from(qid);
    let cdw11 = (u32::from(cqid) << 16) | 1; // CQID=1, PC=1.
    command[40..44].copy_from_slice(&cdw10.to_le_bytes());
    command[44..48].copy_from_slice(&cdw11.to_le_bytes());
    command[48..52].copy_from_slice(&0u32.to_le_bytes()); // CDW12 NVMSETID/reserved upper bits.
    command
}

/// End-to-end validation of the default hardware profile using one shared
/// GuestMachine and the caller's real BlockDevice backend. The probe executes
/// the NVMe admin/I/O queue path through ECAM + BAR0 + PRP DMA, and confirms the
/// modern VirtIO-Net PCI endpoint and link-state config are visible at the
/// default device address. It is a device integration diagnostic, not a VM
/// boot path.
pub fn probe_default_hardware_profile(disk: Arc<dyn BlockDevice>) -> Result<String, String> {
    use crate::gicv3::{ICC_IGRPEN1_EL1, GICD_BASE};
    use crate::guest_bus::{
        GUEST_ECAM_BASE, GUEST_NVME_BAR0_BASE, GUEST_NVME_DEVICE,
        GUEST_VIRTIO_NET_BAR0_BASE,
    };
    use crate::virtio_net::{VIRTIO_NET_DEVICE_ID, VIRTIO_NET_PCI_DEVICE, VIRTIO_VENDOR_ID};

    let geometry = disk.geometry();
    let expected_capacity = u64::from(geometry.sector_size).checked_mul(geometry.sector_count);
    if geometry.capacity_bytes == 0
        || geometry.sector_count == 0
        || !matches!(geometry.sector_size, 512 | 4096)
        || expected_capacity != Some(geometry.capacity_bytes)
    {
        return Err("底层磁盘容量、逻辑扇区大小或扇区总数不一致".to_string());
    }
    let mut expected_sector = vec![0u8; geometry.sector_size as usize];
    disk.read_sectors(0, &mut expected_sector)
        .map_err(|error| format!("Kotlin/DiskDepot 块设备读取 LBA0 失败：{error}"))?;

    let machine = GuestMachine::new(disk.clone(), MachineConfig::default())
        .map_err(|error| format!("默认 GuestMachine 构造失败：{error:?}"))?;
    let nvme_ecam = GUEST_ECAM_BASE + ((GUEST_NVME_DEVICE as u64) << 15);
    let virtio_ecam = GUEST_ECAM_BASE + ((VIRTIO_NET_PCI_DEVICE as u64) << 15);

    let nvme_identity = machine.bus.read_u32(nvme_ecam)
        .map_err(|error| format!("读取 NVMe ECAM 身份失败：{error:?}"))?;
    if nvme_identity & 0xFFFF != 0x1D1D || nvme_identity >> 16 != 0x0001 {
        return Err(format!("NVMe PCI 身份不匹配：0x{nvme_identity:08X}"));
    }
    let virtio_identity = machine.bus.read_u32(virtio_ecam)
        .map_err(|error| format!("读取 VirtIO-Net ECAM 身份失败：{error:?}"))?;
    if virtio_identity & 0xFFFF != u32::from(VIRTIO_VENDOR_ID)
        || virtio_identity >> 16 != u32::from(VIRTIO_NET_DEVICE_ID)
    {
        return Err(format!("VirtIO-Net PCI 身份不匹配：0x{virtio_identity:08X}"));
    }

    // Enable Memory Space on the VirtIO function, then read the link status
    // through its device-specific configuration capability. The default
    // OfflineVirtioNetBackend must remain explicitly link-down.
    machine.bus.write_u16(virtio_ecam + 0x04, 0x0002)
        .map_err(|error| format!("启用 VirtIO-Net PCI Memory Space 失败：{error:?}"))?;
    let mut virtio_status = [0u8; 2];
    machine.bus.read_physical(GUEST_VIRTIO_NET_BAR0_BASE + 0x3006, &mut virtio_status)
        .map_err(|error| format!("读取 VirtIO-Net device status 失败：{error:?}"))?;
    let virtio_link_status = u16::from_le_bytes(virtio_status);
    if virtio_link_status & 1 != 0 {
        return Err("默认 OfflineVirtioNetBackend 意外报告 link-up".to_string());
    }

    // Enable GIC Group 1 and the NVMe INTx SPI used by the bounded controller.
    machine.bus.write_u32(GICD_BASE, 2)
        .map_err(|error| format!("启用 GIC Distributor 失败：{error:?}"))?;
    machine.bus.write_u32(GICD_BASE + 0x108, 1)
        .map_err(|error| format!("启用 NVMe SPI64 失败：{error:?}"))?;
    if !machine.bus.gic_write_sysreg(ICC_IGRPEN1_EL1, 1) {
        return Err("无法启用 GIC Group 1 CPU interface".to_string());
    }

    let admin_sq = machine.config.ram_base + 0x20_000;
    let admin_cq = machine.config.ram_base + 0x21_000;
    let io_cq = machine.config.ram_base + 0x22_000;
    let io_sq = machine.config.ram_base + 0x23_000;
    let data_gpa = machine.config.ram_base + 0x24_000;
    machine.bus.write_u32(nvme_ecam + 0x10, GUEST_NVME_BAR0_BASE as u32 | 0x4)
        .map_err(|error| format!("分配 NVMe BAR0 失败：{error:?}"))?;
    machine.bus.write_u32(nvme_ecam + 0x14, 0)
        .map_err(|error| format!("设置 NVMe BAR1 失败：{error:?}"))?;
    machine.bus.write_u16(nvme_ecam + 0x04, 0x0006)
        .map_err(|error| format!("启用 NVMe PCI Memory/Bus Master 失败：{error:?}"))?;

    machine.bus.write_u32(GUEST_NVME_BAR0_BASE + 0x24, 3 | (3 << 16))
        .map_err(|error| format!("设置 NVMe Admin Queue Attributes 失败：{error:?}"))?;
    machine.bus.write_u64(GUEST_NVME_BAR0_BASE + 0x28, admin_sq)
        .map_err(|error| format!("设置 NVMe ASQ 失败：{error:?}"))?;
    machine.bus.write_u64(GUEST_NVME_BAR0_BASE + 0x30, admin_cq)
        .map_err(|error| format!("设置 NVMe ACQ 失败：{error:?}"))?;
    machine.bus.write_u32(GUEST_NVME_BAR0_BASE + 0x14, 1 | (6 << 16) | (4 << 20))
        .map_err(|error| format!("启用 NVMe Controller 失败：{error:?}"))?;
    if machine.bus.read_u32(GUEST_NVME_BAR0_BASE + 0x1C)
        .map_err(|error| format!("读取 NVMe CSTS 失败：{error:?}"))? & 1 == 0
    {
        return Err("NVMe Controller 未进入 Ready 状态".to_string());
    }

    let submit_admin = |slot: u64, command: &[u8; 64]| -> Result<(), String> {
        machine.load_guest_physical(admin_sq + slot * 64, command)
            .map_err(|error| format!("写入 NVMe Admin SQ 失败：{error:?}"))?;
        machine.bus.write_u32(GUEST_NVME_BAR0_BASE + 0x1000, (slot + 1) as u32)
            .map_err(|error| format!("敲响 NVMe Admin SQ doorbell 失败：{error:?}"))?;
        let mut admin_completion = [0u8; 16];
        machine.ram.read_bytes(admin_cq + slot * 16, &mut admin_completion)
            .map_err(|error| format!("读取 NVMe Admin completion 失败：{error:?}"))?;
        let admin_cid = u16::from_le_bytes([admin_completion[12], admin_completion[13]]);
        let admin_status = u16::from_le_bytes([admin_completion[14], admin_completion[15]]) & 0xFFFE;
        let command_cid = u16::from_le_bytes([command[2], command[3]]);
        if admin_cid != command_cid || admin_status != 0 {
            return Err(format!("NVMe Admin command completion 不成功：CID={admin_cid} expected={command_cid}, status=0x{admin_status:04X}"));
        }
        let mut gic = machine.gic.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let intid = gic.acknowledge();
        if intid != 64 { return Err(format!("NVMe Admin completion IRQ 错误：INTID={intid}")); }
        gic.end_of_interrupt(intid)
            .map_err(|error| format!("结束 NVMe Admin IRQ 失败：{error:?}"))?;
        Ok(())
    };

    // Create one interrupt-enabled I/O Completion Queue.
    let create_cq = build_create_io_cq_command(1, 1, 4, io_cq);
    submit_admin(0, &create_cq)?;

    // Create one I/O Submission Queue attached to CQID 1.
    let create_sq = build_create_io_sq_command(2, 1, 4, io_sq, 1);
    submit_admin(1, &create_sq)?;

    // Execute one real NVMe READ command against the Kotlin/DiskDepot-backed
    // block object. The controller's PRP DMA writes into the same GuestRam
    // used by GuestMachine, not into a diagnostic-only shadow buffer.
    let mut read = [0u8; 64];
    read[0] = 0x02;
    read[2..4].copy_from_slice(&3u16.to_le_bytes());
    read[4..8].copy_from_slice(&1u32.to_le_bytes());
    read[24..32].copy_from_slice(&data_gpa.to_le_bytes());
    read[40..44].copy_from_slice(&0u32.to_le_bytes());
    read[48..52].copy_from_slice(&0u32.to_le_bytes());
    machine.load_guest_physical(io_sq, &read)
        .map_err(|error| format!("写入 NVMe I/O SQ 失败：{error:?}"))?;
    machine.bus.write_u32(GUEST_NVME_BAR0_BASE + 0x1008, 1)
        .map_err(|error| format!("敲响 NVMe I/O SQ doorbell 失败：{error:?}"))?;

    let mut actual_sector = vec![0u8; geometry.sector_size as usize];
    machine.ram.read_bytes(data_gpa, &mut actual_sector)
        .map_err(|error| format!("读取 Guest PRP DMA 数据失败：{error:?}"))?;
    if actual_sector != expected_sector {
        return Err("Guest NVMe READ LBA0 与 DiskDepot VirtualBlockDevice 返回的数据不一致".to_string());
    }
    let mut completion = [0u8; 16];
    machine.ram.read_bytes(io_cq, &mut completion)
        .map_err(|error| format!("读取 NVMe I/O completion 失败：{error:?}"))?;
    let status = u16::from_le_bytes([completion[14], completion[15]]) & 0xFFFE;
    let completion_cid = u16::from_le_bytes([completion[12], completion[13]]);
    if status != 0 || completion_cid != 3 {
        return Err(format!("NVMe I/O completion 不匹配：CID={completion_cid} expected=3, status=0x{status:04X}"));
    }

    // Drain the final I/O completion interrupt to prove the default GIC path
    // remains connected. The VirtIO link stays down until a host backend exists.
    let mut gic = machine.gic.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let intid = gic.acknowledge();
    if intid != 64 { return Err(format!("NVMe I/O completion IRQ 错误：INTID={intid}")); }
    gic.end_of_interrupt(intid).map_err(|error| format!("结束 NVMe I/O IRQ 失败：{error:?}"))?;
    drop(gic);

    Ok(format!(
        "PASS：默认 GuestMachine 硬件数据路径验证通过\nNVMe：PCI 00:01.0 · 1D1D:0001 · Admin/I/O Queue · PRP DMA\nVirtIO-Net：PCI 00:02.0 · {VIRTIO_VENDOR_ID:04X}:{VIRTIO_NET_DEVICE_ID:04X} · BAR0 已接入 · 默认 Offline link-down\n磁盘后端：Kotlin DiskDepot VirtualBlockDevice → JNI → Rust BlockDevice → Guest NVMe\nLBA0：{} bytes，Guest DMA 与 DiskDepot 原始数据逐字节一致\nGPU：Disabled（按默认硬件策略暂缓）\n边界：这是实际 NVMe/PCI/Guest RAM 集成自测，不代表 EDK2、Windows 驱动或 Windows 启动已完成。",
        geometry.sector_size
    ))
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::block_device::{BlockError, BlockGeometry};
    use crate::guest_bus::{GUEST_ECAM_BASE, GUEST_NVME_BAR0_BASE, GUEST_NVME_DEVICE};
    use crate::gicv3::{ICC_EOIR1_EL1, ICC_IAR1_EL1, ICC_IGRPEN1_EL1, GICD_BASE};
    use crate::guest_cpu::GuestCpuStop;
    use crate::psci::{PSCI_SYSTEM_OFF_FID, PSCI_VERSION_FID, PSCI_VERSION_1_1};

    struct MemoryDisk;
    impl BlockDevice for MemoryDisk {
        fn geometry(&self) -> BlockGeometry {
            BlockGeometry { capacity_bytes: 1024 * 1024, sector_size: 512, sector_count: 2048, writable: false }
        }
        fn read_sectors(&self, _lba: u64, output: &mut [u8]) -> Result<(), BlockError> {
            output.fill(0x5A);
            Ok(())
        }
        fn write_sectors(&self, _lba: u64, _input: &[u8]) -> Result<(), BlockError> { Err(BlockError::ReadOnly) }
        fn flush(&self) -> Result<(), BlockError> { Ok(()) }
    }

    struct MemoryDisk4k;
    impl BlockDevice for MemoryDisk4k {
        fn geometry(&self) -> BlockGeometry {
            BlockGeometry { capacity_bytes: 4 * 1024 * 1024, sector_size: 4096, sector_count: 1024, writable: false }
        }
        fn read_sectors(&self, _lba: u64, output: &mut [u8]) -> Result<(), BlockError> {
            output.fill(0xA5);
            Ok(())
        }
        fn write_sectors(&self, _lba: u64, _input: &[u8]) -> Result<(), BlockError> { Err(BlockError::ReadOnly) }
        fn flush(&self) -> Result<(), BlockError> { Ok(()) }
    }

    fn machine() -> GuestMachine {
        GuestMachine::new(Arc::new(MemoryDisk), MachineConfig::default()).unwrap()
    }

    fn write_admin_command(machine: &GuestMachine, sq_base: u64, slot: u64, command: &[u8; 64]) {
        machine.load_guest_physical(sq_base + slot * 64, command).unwrap();
        machine.bus.write_u32(GUEST_NVME_BAR0_BASE + 0x1000, (slot + 1) as u32).unwrap();
    }

    fn drain_nvme_admin_interrupt(machine: &GuestMachine) {
        let mut gic = machine.gic.lock().unwrap();
        let intid = gic.acknowledge();
        assert_eq!(intid, 64);
        gic.end_of_interrupt(intid).unwrap();
    }

    #[test]
    fn machine_rejects_entry_pc_inside_reserved_acpi_table_window() {
        let config = MachineConfig {
            entry_pc: DEFAULT_GUEST_RAM_BASE + ACPI_TABLES_OFFSET,
            ..MachineConfig::default()
        };
        assert_eq!(GuestMachine::new(Arc::new(MemoryDisk), config).err(), Some(MachineError::InvalidConfiguration));
    }

    #[test]
    fn machine_rejects_entry_pc_that_overflows_when_fetch_width_is_added() {
        let config = MachineConfig { entry_pc: u64::MAX & !3, ..MachineConfig::default() };
        assert_eq!(GuestMachine::new(Arc::new(MemoryDisk), config).err(), Some(MachineError::InvalidConfiguration));
    }

    #[test]
    fn default_hardware_probe_reads_real_disk_sector_through_guest_nvme_and_enumerates_virtio() {
        let report = probe_default_hardware_profile(Arc::new(MemoryDisk)).unwrap();
        assert!(report.starts_with("PASS：默认 GuestMachine 硬件数据路径验证通过"));
        assert!(report.contains("NVMe：PCI 00:01.0"));
        assert!(report.contains("VirtIO-Net：PCI 00:02.0"));
        assert!(report.contains("逐字节一致"));
        assert!(report.contains("GPU：Disabled"));
    }

    #[test]
    fn default_hardware_probe_supports_4k_logical_sector_nvme_media() {
        let report = probe_default_hardware_profile(Arc::new(MemoryDisk4k)).unwrap();
        assert!(report.contains("LBA0：4096 bytes"));
        assert!(report.contains("Guest DMA 与 DiskDepot 原始数据逐字节一致"));
    }

    #[test]
    fn default_hardware_probe_rejects_inconsistent_backend_geometry() {
        struct BadGeometry;
        impl BlockDevice for BadGeometry {
            fn geometry(&self) -> BlockGeometry {
                BlockGeometry { capacity_bytes: 1024 * 1024, sector_size: 512, sector_count: 1, writable: false }
            }
            fn read_sectors(&self, _lba: u64, _output: &mut [u8]) -> Result<(), BlockError> { Ok(()) }
            fn write_sectors(&self, _lba: u64, _input: &[u8]) -> Result<(), BlockError> { Err(BlockError::ReadOnly) }
            fn flush(&self) -> Result<(), BlockError> { Ok(()) }
        }
        assert!(probe_default_hardware_profile(Arc::new(BadGeometry)).unwrap_err().contains("扇区总数不一致"));
    }

    #[test]
    fn default_machine_profile_uses_nvme_virtio_net_and_no_gpu() {
        let config = MachineConfig::default();
        assert_eq!(config.storage_controller, StorageControllerModel::Nvme);
        assert_eq!(config.network_controller, NetworkControllerModel::VirtioNet);
        assert_eq!(config.graphics_controller, GraphicsControllerModel::Disabled);
        let machine = machine();
        let virtio_id = machine.bus.read_u32(crate::guest_bus::GUEST_ECAM_BASE
            + ((crate::virtio_net::VIRTIO_NET_PCI_DEVICE as u64) << 15)).unwrap();
        assert_eq!(virtio_id & 0xFFFF, crate::virtio_net::VIRTIO_VENDOR_ID as u32);
        assert_eq!(virtio_id >> 16, crate::virtio_net::VIRTIO_NET_DEVICE_ID as u32);
    }

    #[test]
    fn integrated_cpu_fetches_and_executes_from_guest_system_ram() {
        let mut machine = machine();
        let pc = machine.config.entry_pc;
        machine.load_guest_physical(pc, &0xD503_201Fu32.to_le_bytes()).unwrap(); // NOP
        assert_eq!(machine.step().unwrap(), GuestCpuStop::Executed);
        assert_eq!(machine.cpu.core.pc, pc + 4);
        assert_eq!(machine.cpu.steps, 1);
    }

    #[test]
    fn firmware_tables_are_installed_in_the_same_guest_ram_seen_by_cpu() {
        let machine = machine();
        let mut signature = [0u8; 8];
        machine.ram.read_bytes(machine.acpi_rsdp_gpa(), &mut signature).unwrap();
        assert_eq!(&signature, b"RSD PTR ");
        let mut fadt_sig = [0u8; 4];
        machine.ram.read_bytes(machine.acpi.fadt_gpa, &mut fadt_sig).unwrap();
        assert_eq!(&fadt_sig, b"FACP");
    }

    #[test]
    fn pci_ecam_enumerates_nvme_from_machine_guest_bus() {
        let machine = machine();
        let address = GUEST_ECAM_BASE + ((GUEST_NVME_DEVICE as u64) << 15);
        assert_eq!(machine.bus.read_u32(address).unwrap() & 0xFFFF, 0x1D1D);
    }

    #[test]
    fn guest_smc_psci_call_returns_version_through_machine_cpu() {
        let mut machine = machine();
        let pc = machine.config.entry_pc;
        machine.load_guest_physical(pc, &0xD400_0003u32.to_le_bytes()).unwrap(); // SMC #0
        machine.cpu.core.x[0] = PSCI_VERSION_FID as u64;
        assert_eq!(machine.step().unwrap(), GuestCpuStop::Executed);
        assert_eq!(machine.cpu.core.x[0], PSCI_VERSION_1_1 as u64);
        assert_eq!(machine.cpu.core.pc, pc + 4);
    }

    #[test]
    fn guest_smc_psci_system_off_stops_machine_cpu() {
        let mut machine = machine();
        let pc = machine.config.entry_pc;
        machine.load_guest_physical(pc, &0xD400_0003u32.to_le_bytes()).unwrap();
        machine.cpu.core.x[0] = PSCI_SYSTEM_OFF_FID as u64;
        assert_eq!(machine.step().unwrap(), GuestCpuStop::SystemOff);
        assert!(machine.cpu.core.halted);
    }

    #[test]
    fn hvc_psci_conduit_matches_fadt_and_guest_cpu_dispatch() {
        let config = MachineConfig {
            acpi: AcpiPlatformConfig { psci_use_hvc: true, ..AcpiPlatformConfig::default() },
            ..MachineConfig::default()
        };
        let mut machine = GuestMachine::new(Arc::new(MemoryDisk), config).unwrap();
        let pc = machine.config.entry_pc;
        machine.load_guest_physical(pc, &0xD400_0002u32.to_le_bytes()).unwrap(); // HVC #0
        machine.cpu.core.x[0] = PSCI_VERSION_FID as u64;
        assert_eq!(machine.step().unwrap(), GuestCpuStop::Executed);
        assert_eq!(machine.cpu.core.x[0], PSCI_VERSION_1_1 as u64);
        let mut fadt = [0u8; 2];
        machine.ram.read_bytes(machine.acpi.fadt_gpa + 129, &mut fadt).unwrap();
        assert_eq!(u16::from_le_bytes(fadt), 3); // PSCI_COMPLIANT | PSCI_USE_HVC.
    }

    #[test]
    fn hvc_platform_does_not_silently_intercept_smc_psci_calls() {
        let config = MachineConfig {
            acpi: AcpiPlatformConfig { psci_use_hvc: true, ..AcpiPlatformConfig::default() },
            ..MachineConfig::default()
        };
        let mut machine = GuestMachine::new(Arc::new(MemoryDisk), config).unwrap();
        let pc = machine.config.entry_pc;
        machine.load_guest_physical(pc, &0xD400_0003u32.to_le_bytes()).unwrap(); // SMC #0
        machine.cpu.core.x[0] = PSCI_VERSION_FID as u64;
        assert_eq!(machine.step().unwrap(), GuestCpuStop::ExceptionEntered);
        assert_eq!(machine.cpu.core.pc, (machine.config.entry_pc & !0x7FF) + 0x200);
        assert_ne!(machine.cpu.core.x[0], PSCI_VERSION_1_1 as u64);
    }

    #[test]
    fn nvme_create_queue_admin_commands_encode_cdw10_cdw11_and_cdw12_correctly() {
        let cq = build_create_io_cq_command(1, 1, 4, 0x22_000);
        assert_eq!(cq[0], 0x05);
        assert_eq!(u16::from_le_bytes([cq[2], cq[3]]), 1);
        assert_eq!(u32::from_le_bytes(cq[40..44].try_into().unwrap()), 0x0003_0001); // QID 1, QSIZE 3.
        assert_eq!(u32::from_le_bytes(cq[44..48].try_into().unwrap()), 0x0000_0003); // PC | IEN, IV 0.
        assert_eq!(u64::from_le_bytes(cq[24..32].try_into().unwrap()), 0x22_000);

        let sq = build_create_io_sq_command(2, 1, 4, 0x23_000, 1);
        assert_eq!(sq[0], 0x01);
        assert_eq!(u16::from_le_bytes([sq[2], sq[3]]), 2);
        assert_eq!(u32::from_le_bytes(sq[40..44].try_into().unwrap()), 0x0003_0001); // QID 1, QSIZE 3.
        assert_eq!(u32::from_le_bytes(sq[44..48].try_into().unwrap()), 0x0001_0001); // CQID 1, PC 1.
        assert_eq!(u32::from_le_bytes(sq[48..52].try_into().unwrap()), 0); // CDW12.
    }

    #[test]
    fn guest_nvme_read_completion_reaches_cpu_through_gic_and_guest_ack_eoi() {
        let mut machine = machine();
        let ecam = GUEST_ECAM_BASE + ((GUEST_NVME_DEVICE as u64) << 15);
        let admin_sq = machine.config.ram_base + 0x20_000;
        let admin_cq = machine.config.ram_base + 0x21_000;
        let io_cq = machine.config.ram_base + 0x22_000;
        let io_sq = machine.config.ram_base + 0x23_000;
        let data = machine.config.ram_base + 0x24_000;

        // Enable PCI memory and bus mastering for the NVMe endpoint.
        machine.bus.write_u32(ecam + 0x10, GUEST_NVME_BAR0_BASE as u32 | 0x4).unwrap();
        machine.bus.write_u32(ecam + 0x14, 0).unwrap();
        machine.bus.write_u16(ecam + 0x04, 0x0006).unwrap();

        // Enable GIC Group 1 and SPI 64 (NVMe vector 0 in this model).
        machine.bus.write_u32(GICD_BASE, 2).unwrap();
        machine.bus.write_u32(GICD_BASE + 0x108, 1).unwrap();
        assert!(machine.bus.gic_write_sysreg(ICC_IGRPEN1_EL1, 1));

        // Create Admin queues and enable the controller.
        machine.bus.write_u32(GUEST_NVME_BAR0_BASE + 0x24, 3 | (3 << 16)).unwrap();
        machine.bus.write_u64(GUEST_NVME_BAR0_BASE + 0x28, admin_sq).unwrap();
        machine.bus.write_u64(GUEST_NVME_BAR0_BASE + 0x30, admin_cq).unwrap();
        machine.bus.write_u32(GUEST_NVME_BAR0_BASE + 0x14, 1 | (6 << 16) | (4 << 20)).unwrap();
        assert_eq!(machine.bus.read_u32(GUEST_NVME_BAR0_BASE + 0x1C).unwrap() & 1, 1);

        // Admin Create I/O CQ: QID=1, four entries, physically contiguous,
        // interrupt enabled, transport vector 0.
        let create_cq = build_create_io_cq_command(1, 1, 4, io_cq);
        write_admin_command(&machine, admin_sq, 0, &create_cq);
        drain_nvme_admin_interrupt(&machine);

        // Admin Create I/O SQ: QID=1, four entries, linked to CQID=1.
        let create_sq = build_create_io_sq_command(2, 1, 4, io_sq, 1);
        write_admin_command(&machine, admin_sq, 1, &create_sq);
        drain_nvme_admin_interrupt(&machine);

        // Submit one-sector READ through the BAR0 I/O SQ doorbell. The Native
        // BlockDevice returns 0x5A; PRP DMA must place it into the shared RAM.
        let mut read = [0u8; 64];
        read[0] = 0x02;
        read[2..4].copy_from_slice(&3u16.to_le_bytes());
        read[4..8].copy_from_slice(&1u32.to_le_bytes());
        read[24..32].copy_from_slice(&data.to_le_bytes());
        machine.load_guest_physical(io_sq, &read).unwrap();
        machine.bus.write_u32(GUEST_NVME_BAR0_BASE + 0x1008, 1).unwrap();
        let mut sector = [0u8; 512];
        machine.ram.read_bytes(data, &mut sector).unwrap();
        assert_eq!(sector, [0x5A; 512]);

        // The NVMe completion raised SPI64. The guest CPU enters its EL1h IRQ
        // vector, then guest ICC_IAR1_EL1 and ICC_EOIR1_EL1 accesses acknowledge
        // and complete the interrupt through the same GIC instance.
        machine.cpu.privilege.pstate &= !(1 << 7);
        assert_eq!(machine.step().unwrap(), GuestCpuStop::ExceptionEntered);
        assert_eq!(machine.cpu.core.pc, (machine.config.entry_pc & !0x7FF) + 0x280);
        let irq_handler_pc = machine.cpu.core.pc;
        assert_eq!(machine.cpu.execute_operation(
            &machine.bus, irq_handler_pc,
            crate::translator::Operation::SystemReg { read: true, rt: 0, key: ICC_IAR1_EL1 },
        ).unwrap(), GuestCpuStop::Executed);
        assert_eq!(machine.cpu.core.x[0], 64);
        machine.cpu.core.x[1] = 64;
        machine.cpu.execute_operation(
            &machine.bus, irq_handler_pc,
            crate::translator::Operation::SystemReg { read: false, rt: 1, key: ICC_EOIR1_EL1 },
        ).unwrap();
        assert!(!machine.bus.gic_has_pending());
    }


    #[test]
    fn machine_exports_matching_uefi_acpi_pointer_and_memory_classification() {
        let machine = machine();
        let entry = machine.uefi_acpi_configuration_table_entry();
        assert_eq!(entry.guid, crate::firmware::ACPI_20_TABLE_GUID);
        assert_eq!(entry.table_gpa, machine.acpi.rsdp_gpa);
        assert!(machine.firmware_memory_layout.validate());
        assert!(machine.firmware_memory_layout.regions.iter().any(|region|
            region.memory_type == crate::firmware::UefiMemoryType::AcpiReclaimMemory
                && region.physical_start == machine.acpi.reserved_base));
        assert!(machine.firmware_memory_layout.regions.iter().any(|region|
            region.memory_type == crate::firmware::UefiMemoryType::MemoryMappedIo
                && region.physical_start == crate::guest_bus::GUEST_ECAM_BASE));
        let descriptors = machine.uefi_memory_descriptors().unwrap();
        assert_eq!(descriptors.len(), machine.firmware_memory_layout.regions.len());
        assert!(descriptors.iter().any(|descriptor|
            descriptor.physical_start == machine.acpi.reserved_base
                && descriptor.memory_type == crate::firmware::UefiMemoryType::AcpiReclaimMemory as u32));
    }

    #[test]
    fn machine_rejects_acpi_topology_that_does_not_match_runtime_bus() {
        let config = MachineConfig {
            acpi: AcpiPlatformConfig { ecam_base: 0xD000_0000, ..AcpiPlatformConfig::default() },
            ..MachineConfig::default()
        };
        assert!(matches!(
            GuestMachine::new(Arc::new(MemoryDisk), config),
            Err(MachineError::InvalidConfiguration)
        ));
    }

}
