#!/usr/bin/env python3
"""Static source-wiring checks for Guest ECAM -> BAR0 -> NVMe -> Guest RAM -> RAW.

This catches accidental removal of the integration path. It is not a Rust
compiler or runtime test; the corresponding Rust unit tests are in-source.
"""
from pathlib import Path
import sys

ROOT = Path(__file__).resolve().parents[1]
lib_rs = (ROOT / "native/src/lib.rs").read_text(encoding="utf-8")
nvme_rs = (ROOT / "native/src/nvme.rs").read_text(encoding="utf-8")
pci_rs = (ROOT / "native/src/pci_nvme.rs").read_text(encoding="utf-8")
bus_rs = (ROOT / "native/src/guest_bus.rs").read_text(encoding="utf-8")
ram_rs = (ROOT / "native/src/guest_memory.rs").read_text(encoding="utf-8")

checks = {
    "Guest RAM and Guest physical bus modules are compiled": all(x in lib_rs for x in ["mod guest_memory;", "mod guest_bus;"]),
    "GuestRam implements the NVMe GuestPhysicalMemory contract": "impl GuestPhysicalMemory for GuestRam" in ram_rs,
    "Guest RAM uses a fixed allocation with bounded GPA ranges": all(x in ram_rs for x in ["base_gpa", "checked_add", "RwLock<Box<[u8]>>"]),
    "Guest RAM validates zero-length reads and writes instead of bypassing GPA checks": all(x in ram_rs for x in ["let range = self.range(address, output.len())?;", "let range = self.range(address, input.len())?;"]),
    "Guest RAM zero-length regression test covers out-of-range operations": all(x in ram_rs for x in ["read_bytes(0x3000, &mut empty)", "write_bytes(0x3000, &empty)"]),
    "Guest PCI root decodes ECAM bus/device/function/register fields": all(x in bus_rs for x in ["relative >> 20", "relative >> 15", "relative >> 12", "relative & 0x0FFF"]),
    "Absent PCI functions read as all ones": "return Ok(all_ones(width)?)" in bus_rs,
    "Guest system bus routes RAM, ECAM and BAR MMIO": all(x in bus_rs for x in ["read_physical", "write_physical", "read_ecam", "write_ecam", "read_mmio", "write_mmio"]),
    "Guest bus uses fixed ECAM and BAR physical apertures": all(x in bus_rs for x in ["GUEST_ECAM_BASE: u64 = 0xE000_0000", "GUEST_ECAM_SIZE: u64 = 0x0010_0000", "GUEST_NVME_BAR0_BASE: u64 = 0xF000_0000"]),
    "Guest bus constructor rejects RAM overlap with every reserved aperture": all(x in bus_rs for x in ["let mut reserved = vec![", "(GUEST_ECAM_BASE, GUEST_ECAM_SIZE)", "(GUEST_NVME_BAR0_BASE, crate::pci_nvme::NVME_BAR0_SIZE)", "if pci.has_virtio_net()", "(GUEST_VIRTIO_NET_BAR0_BASE, VIRTIO_NET_BAR0_SIZE)", "reserved.iter().any", "overlaps_range(ram.base_gpa(), ram.size(), *base, *size as usize)"]),
    "Guest RAM is protected from ECAM and fixed BAR overlap": "AddressMapConflict" in bus_rs and "GUEST_ECAM_SIZE" in bus_rs,
    "BAR0 assignment is constrained to the reserved machine aperture": "UnsupportedBarMapping" in bus_rs and "GUEST_NVME_BAR0_BASE" in bus_rs,
    "NVMe DMA receives GuestRam rather than a separate diagnostic buffer": "NvmeController::new(guest_ram.clone(), backend.clone(), None)" in nvme_rs,
    "NVMe probe constructs GuestPciRootComplex and GuestSystemBus": all(x in nvme_rs for x in ["GuestPciRootComplex::new", "GuestSystemBus::new"]),
    "Guest ECAM config writes assign BAR0 and enable MSE/BME": all(x in nvme_rs for x in ["function_ecam + 0x10", "function_ecam + 0x14", "function_ecam + 0x04", "0x0006"]),
    "NVMe queue setup and doorbells route through Guest physical BAR addresses": all(x in nvme_rs for x in ["bus.write_u32(bar + BAR0_DOORBELL", "bus.write_u32(bar + BAR0_DOORBELL + 8"]),
    "NVMe PRP validation rejects overlapping DMA payload aliases": "must not map multiple portions of one DMA" in nvme_rs,
    "PCI function enforces MSE, BME and BAR address bounds": all(x in pci_rs for x in ["memory_space_enabled", "bus_master_enabled", "guest_address < base || end > bar_end"]),
}

failed = [name for name, ok in checks.items() if not ok]
for name, ok in checks.items():
    print(f"{'PASS' if ok else 'FAIL'} {name}")
if failed:
    print(f"{len(failed)} static wiring check(s) failed", file=sys.stderr)
    sys.exit(1)
print(f"Guest PCI / RAM / NVMe wiring static checks: {len(checks)} passed")
print("Scope: source-text consistency only; not Rust compilation, Guest CPU execution, PCIe transport conformance, APK build or device execution.")
