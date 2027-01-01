#!/usr/bin/env python3
"""Static wiring checks for the default modern VirtIO-Net PCI endpoint.

This verifies source integration and key invariants, not Rust compilation or
real guest-driver / host-network operation.
"""
from pathlib import Path
import sys

ROOT = Path(__file__).resolve().parents[1]
virtio = (ROOT / "native/src/virtio_net.rs").read_text(encoding="utf-8")
bus = (ROOT / "native/src/guest_bus.rs").read_text(encoding="utf-8")
machine = (ROOT / "native/src/machine.rs").read_text(encoding="utf-8")
firmware = (ROOT / "native/src/firmware.rs").read_text(encoding="utf-8")
lib_rs = (ROOT / "native/src/lib.rs").read_text(encoding="utf-8")
activity = (ROOT / "app/src/main/java/com/droidwin/arm64/MainActivity.kt").read_text(encoding="utf-8")

checks = {
    "VirtIO-Net module is compiled": "mod virtio_net;" in lib_rs,
    "Modern VirtIO network PCI identity is declared": all(x in virtio for x in ["VIRTIO_VENDOR_ID: u16 = 0x1AF4", "VIRTIO_NET_DEVICE_ID: u16 = 0x1041", "VIRTIO_NET_PCI_DEVICE: u8 = 2"]),
    "PCI vendor capabilities expose common/notify/ISR/device config": all(x in virtio for x in ["VIRTIO_PCI_CAP_COMMON", "VIRTIO_PCI_CAP_NOTIFY", "VIRTIO_PCI_CAP_ISR", "VIRTIO_PCI_CAP_DEVICE", "write_virtio_cap"]),
    "Modern VERSION_1 and MAC/STATUS feature negotiation is modeled": all(x in virtio for x in ["F_MAC", "F_STATUS", "F_VERSION_1", "STATUS_FEATURES_OK", "FeatureNegotiation"]),
    "Split RX/TX queues and descriptor-chain validation exist": all(x in virtio for x in ["queues: [VirtQueue; 2]", "fn read_chain", "DESC_F_NEXT", "DESC_F_WRITE", "MAX_CHAIN_SEGMENTS"]),
    "Guest DMA validates all descriptors and queue ring ranges": all(x in virtio for x in ["self.memory.validate_range(queue.desc", "self.memory.validate_range(queue.avail", "self.memory.validate_range(queue.used", "InvalidDescriptor"]),
    "TX and RX paths use backend and complete used rings": all(x in virtio for x in ["self.backend.transmit", "self.backend.receive", "complete_used", "self.raise_interrupt"]),
    "Offline backend is explicit and reports link-down": all(x in virtio for x in ["OfflineVirtioNetBackend", "fn link_up(&self) -> bool { false }", "default backend"]),
    "VirtIO PCI INTx is level-held until the ISR is read": all(x in virtio for x in ["set_spi_line(VIRTIO_NET_IRQ, self.isr_status != 0)", "update_interrupt_line()", "isr_read_deasserts_level_triggered_gic_spi", "tx_rejects_unnegotiated_header_offload_fields"]),
    "PCI root routes device 2 ECAM and BAR0": all(x in bus for x in ["new_with_virtio_net", "VIRTIO_NET_PCI_DEVICE =>", "function.read_config(register, width)", "self.virtio_net.as_mut()", ".read_bar0(address, width)", ".write_bar0(address, width, value)"]),
    "Machine default hardware profile is NVMe + VirtIO-Net + GPU disabled": all(x in machine for x in ["StorageControllerModel::Nvme", "NetworkControllerModel::VirtioNet", "GraphicsControllerModel::Disabled", "new_with_virtio_net"]),
    "GuestMachine imports the concrete VirtIO constructor and offline backend used by its profile": "use crate::virtio_net::{OfflineVirtioNetBackend, VirtioNetPciFunction};" in machine and "Arc::new(OfflineVirtioNetBackend)" in machine,
    "ACPI _CRS and EFI memory map include VirtIO BAR0": all(x in firmware for x in ["GUEST_VIRTIO_NET_BAR0_BASE", "VIRTIO_NET_BAR0_SIZE"]),
    "ACPI _PRT maps VirtIO INTA to its runtime GIC SPI": all(x in firmware for x in ["_PRT routes legacy PCI INTA", "VIRTIO_NET_IRQ", "dsdt_pci_prt_routes_nvme_and_virtio_intx_to_runtime_gsis"]),
    "VirtIO and NVMe PCI interrupt line fields match ACPI _PRT": all(x in bus + firmware + (ROOT / "native/src/pci_nvme.rs").read_text(encoding="utf-8") for x in ["NVME_INTX_GSI_BASE", "config[0x3C]", "config[0x3D]"]),
    "Android UI documents the default device profile": all(x in activity for x in ["NVMe 系统盘", "VirtIO-Net 网络", "GPU 暂缓"]),
    "Rust unit tests cover PCI identity, negotiation, queue bounds, TX/RX and ISR deassert": all(x in virtio for x in ["pci_identity_reports_modern_virtio_network_class_and_capability_list", "feature_negotiation_requires_virtio_version_1", "queue_enable_rejects_unaligned_and_overlapping_guest_rings", "transmit_queue_reads_guest_descriptors_and_completes_used_ring", "isr_read_deasserts_level_triggered_gic_spi", "tx_rejects_unnegotiated_header_offload_fields"]),
}

failed = [name for name, ok in checks.items() if not ok]
for name, ok in checks.items():
    print(f"{'PASS' if ok else 'FAIL'} {name}")
if failed:
    print(f"{len(failed)} VirtIO static check(s) failed", file=sys.stderr)
    sys.exit(1)
print(f"VirtIO-Net static wiring checks: {len(checks)} passed")
print("Scope: source-text consistency only; not Rust compilation, unit-test execution, Windows driver loading or Android network connectivity.")
