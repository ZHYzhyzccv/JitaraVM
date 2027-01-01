#!/usr/bin/env python3
"""Static source-wiring checks for the bounded Guest ARM64 platform.

This is deliberately not a Rust compiler or emulator. It verifies that the
intended CPU/MMU/exception/GIC/timer/ACPI/PSCI modules remain connected and that
focused Rust regression tests are present in the source tree.
"""
from pathlib import Path
import sys

ROOT = Path(__file__).resolve().parents[1]
checks = []

def require(path: str, needles: list[str], label: str) -> None:
    text = (ROOT / path).read_text(encoding="utf-8")
    missing = [needle for needle in needles if needle not in text]
    checks.append((label, not missing, ", ".join(missing)))

def count_at_least(path: str, needle: str, minimum: int, label: str) -> None:
    text = (ROOT / path).read_text(encoding="utf-8")
    count = text.count(needle)
    checks.append((label, count >= minimum, f"found {count}, expected >= {minimum}"))

# 1) Guest CPU is wired through Stage-1 translation and the physical system bus.
require("native/src/guest_cpu.rs", [
    "use crate::arm64_mmu::", "use crate::guest_bus::{GuestBusError, GuestSystemBus};",
    "self.mmu.translate(bus, regs, pc, MmuAccess::Execute",
    "bus.read_u32(instruction_pa)", "bus.read_physical(physical",
    "bus.write_physical(physical", "Operation::TlbInvalidate",
    "self.exceptions.eret", "self.timer.update_interrupts(bus)",
], "Guest CPU fetch/data/TLBI/ERET/timer routes are connected to GuestSystemBus")
require("native/src/guest_cpu.rs", [
    "fn translate_data_segments(", "let segments = self.translate_data_segments(bus, va, size, MmuAccess::Write)?;",
    "for (physical, length) in segments.iter().copied()",
    "SCTLR_EL1.A enables alignment checking",
], "Guest CPU splits cross-page accesses and pre-translates writes")
count_at_least("native/src/guest_cpu.rs", "fn ", 20, "Guest CPU has a substantive execution implementation")

# 2) ARM64 Stage-1 MMU semantics and negative-path tests.
require("native/src/arm64_mmu.rs", [
    "pub struct Arm64Stage1Mmu", "TCR_EPD0", "TCR_EPD1", "walk_page_tables(",
    "DESC_AF", "DESC_AP_MASK", "DESC_PXN", "DESC_UXN", "TCR_A1", "TCR_AS",
    "mair_attr", "device_memory", "SCTLR_E0E", "SCTLR_EE",
    "    Alignment,", "invalidate_asid", "invalidate_va",
], "Stage-1 MMU includes table walks, permissions, TLB tagging and MAIR checks")
require("native/src/arm64_mmu.rs", [
    "epd0_disables_walk_and_returns_level_zero_translation_fault",
    "mair_device_mapping_is_never_executable_but_remains_data_accessible",
    "big_endian_sctlr_modes_are_rejected_instead_of_misinterpreting_bytes",
    "pan_blocks_el1_data_access_to_el0_accessible_page_but_not_execute",
    "translation_table_walks_must_read_normal_guest_ram_not_mmio",
], "Stage-1 MMU regression tests cover EPD, MAIR, endian, PAN and page-table memory")

# 3) Exception model preserves exception class, vector, ESR and banked stacks.
require("native/src/guest_exception.rs", [
    "pub enum GuestExceptionClass", "GuestExceptionClass::Irq",
    "GuestExceptionClass::Fiq", "GuestExceptionClass::SError",
    "vector_offset(from_el, old_pstate, class)", "SYSREG_ELR_EL1",
    "SYSREG_SPSR_EL1", "SYSREG_ESR_EL1", "SYSREG_FAR_EL1",
    "state.sp_el0", "state.sp_el1", "pub fn eret(",
], "Guest exception entry/return preserves vector class and EL0/EL1 stack banks")
require("native/src/guest_exception.rs", [
    "irq_fiq_and_serror_keep_their_vector_class_and_do_not_synthesize_esr",
    "lower_el_irq_uses_lower_el_irq_vector_not_sync_vector",
    "pc_alignment_fault_uses_the_architectural_exception_class",
    "data_abort_syndrome_reports_valid_fault_class_and_write_direction",
    "eret_rejects_reserved_return_modes_without_mutating_cpu_state",
], "Exception regression tests cover IRQ/FIQ/SError, PC alignment, data abort and ERET")

# 4) GIC + Generic Timer + CPU IRQ paths agree with firmware PPIs.
require("native/src/gicv3.rs", [
    "pub const ICC_IAR1_EL1", "pub const ICC_EOIR1_EL1", "pub const ICC_IGRPEN1_EL1",
    "pub fn raise_spi", "pub fn raise_ppi", "pub fn set_ppi_line",
    "pub fn acknowledge", "pub fn end_of_interrupt", "SPURIOUS_INTERRUPT_ID",
    "if !self.group1_enabled", "BitArray::Group => self.group1[index] = set",
], "GICv3 exposes the modeled SPI/PPI, IAR/EOI and Group-1 behavior")
require("native/src/guest_timer.rs", [
    "GENERIC_TIMER_FREQUENCY", "PHYSICAL_TIMER_PPI", "VIRTUAL_TIMER_PPI",
    "CNTP_CVAL_EL0", "CNTV_CVAL_EL0", "pub fn update_interrupts",
    "set_ppi_line(PHYSICAL_TIMER_PPI", "set_ppi_line(VIRTUAL_TIMER_PPI",
], "Generic Timer runtime drives the physical and virtual EL1 PPIs")
require("native/src/guest_cpu.rs", [
    "fn irq_unmasked_pending", "GuestExceptionClass::Irq", "ICC_IAR1_EL1",
    "ICC_EOIR1_EL1", "ICC_IGRPEN1_EL1",
], "Guest CPU enters IRQ vector and leaves IAR/EOI acknowledgement to guest")
require("native/src/firmware.rs", [
    "non_secure_el1_timer_gsiv", "virtual_el1_timer_gsiv",
    "config.non_secure_el1_timer_gsiv", "config.virtual_el1_timer_gsiv",
], "GTDT timer GSIV values are sourced from the same platform configuration")

# 5) PSCI conduit, ACPI tables, PCI root bridge and pre-boot map.
require("native/src/psci.rs", [
    "PSCI_VERSION_FID", "PSCI_FEATURES_FID", "PSCI_CPU_SUSPEND32_FID",
    "PSCI_CPU_OFF_FID", "PSCI_CPU_ON64_FID", "PSCI_AFFINITY_INFO64_FID",
    "PSCI_SYSTEM_OFF_FID", "PSCI_SYSTEM_RESET_FID", "PsciAction::SystemOff",
], "Single-PE PSCI subset has version/features/power/system service dispatch")
require("native/src/firmware.rs", [
    "build_rsdp", "build_xsdt", "build_fadt", "build_dsdt", "build_madt",
    "build_gtdt", "build_mcfg", "build_pptt", "ACPI_20_TABLE_GUID",
    "PNP0A08", "PNP0A03", "_CBA", "_CRS", "QWord Address Space descriptor",
    "UefiMemoryType::AcpiReclaimMemory", "UefiMemoryType::MemoryMappedIo",
    "UefiMemoryType::ConventionalMemory", "FirmwareMemoryLayout",
    "EfiMemoryDescriptor", "to_efi_memory_descriptors",
], "ACPI/UEFI discovery artifacts include processor, PCIe root, GIC, timer and EFI memory descriptors")
require("native/src/firmware.rs", [
    "dsdt_exposes_pcie_root_bridge_matching_guest_ecam_and_nvme_bar",
    "dsdt_bus_number_resource_preserves_a_full_256_bus_range",
    "fadt_selects_hvc_only_when_the_runtime_conduit_is_hvc",
    "firmware_memory_layout_splits_ram_and_marks_acpi_and_mmio_regions",
    "firmware_memory_layout_rejects_ram_overlap_with_platform_mmio",
    "firmware_memory_layout_serializes_standard_efi_memory_descriptors",
    "dsdt_pci_prt_routes_nvme_and_virtio_intx_to_runtime_gsis",
], "Firmware tests cover PCI resource declarations, INTx routing, PSCI conduit and EFI memory map")
require("native/src/machine.rs", [
    "pub struct GuestMachine", "Arc<GuestRam>", "GuestSystemBus",
    "NvmeController::new(dma_memory, disk, Some(interrupt_sink))",
    "VirtioNetPciFunction::new(", "GuestPciRootComplex::new_with_virtio_net",
    "GuestCpu::new(config.entry_pc, config.initial_el)",
    "build_firmware_memory_layout", "uefi_memory_descriptors", "machine_rejects_entry_pc_inside_reserved_acpi_table_window",
    "guest_nvme_read_completion_reaches_cpu_through_gic_and_guest_ack_eoi",
    "default_machine_profile_uses_nvme_virtio_net_and_no_gpu",
], "GuestMachine constructs shared RAM/bus/CPU/GIC/NVMe/VirtIO-Net/ACPI platform")
require("native/src/machine.rs", [
    "StorageControllerModel { Nvme }", "NetworkControllerModel { VirtioNet }",
    "GraphicsControllerModel { Disabled }", "storage_controller: StorageControllerModel::Nvme",
    "network_controller: NetworkControllerModel::VirtioNet",
    "graphics_controller: GraphicsControllerModel::Disabled",
], "Default device profile is NVMe + VirtIO-Net with GPU deliberately disabled")

# Platform remains explicitly bounded; this prevents accidental overclaiming.
require("native/src/machine.rs", [
    "single-vCPU", "not a UEFI firmware binary", "JIT runner is not retargeted",
], "Machine source retains explicit single-vCPU / non-bootable boundary")

failed = [item for item in checks if not item[1]]
for label, ok, detail in checks:
    print(("PASS" if ok else "FAIL") + " " + label + ("" if ok else f" ({detail})"))
print(f"Guest platform source-wiring checks: {len(checks)-len(failed)}/{len(checks)} passed")
print("Scope: static source consistency only; not Rust compilation, unit-test execution, EDK2 build, APK build or Android device validation.")
sys.exit(1 if failed else 0)
