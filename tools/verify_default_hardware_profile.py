#!/usr/bin/env python3
"""Static regression guard for JitaraVM's default virtual hardware profile."""
from pathlib import Path
import sys

ROOT = Path(__file__).resolve().parents[1]
machine = (ROOT / "native/src/machine.rs").read_text(encoding="utf-8")
bus = (ROOT / "native/src/guest_bus.rs").read_text(encoding="utf-8")
virtio = (ROOT / "native/src/virtio_net.rs").read_text(encoding="utf-8")
firmware = (ROOT / "native/src/firmware.rs").read_text(encoding="utf-8")
activity = (ROOT / "app/src/main/java/com/droidwin/arm64/MainActivity.kt").read_text(encoding="utf-8")
profile = (ROOT / "docs/VIRTUAL_HARDWARE_PROFILE.md").read_text(encoding="utf-8")
gradle = (ROOT / "app/build.gradle.kts").read_text(encoding="utf-8")

checks = {
    "NVMe is the only/default system-disk controller enum": "pub enum StorageControllerModel { Nvme }" in machine and "storage_controller: StorageControllerModel::Nvme" in machine,
    "VirtIO-Net is the only/default network controller enum": "pub enum NetworkControllerModel { VirtioNet }" in machine and "network_controller: NetworkControllerModel::VirtioNet" in machine,
    "GPU is explicitly disabled in the default profile": "pub enum GraphicsControllerModel { Disabled }" in machine and "graphics_controller: GraphicsControllerModel::Disabled" in machine,
    "GuestMachine imports and constructs the concrete VirtIO device": "use crate::virtio_net::{OfflineVirtioNetBackend, VirtioNetPciFunction};" in machine and "Arc::new(OfflineVirtioNetBackend)" in machine,
    "PCI device 2 is routed to the VirtIO-Net endpoint": "VIRTIO_NET_PCI_DEVICE =>" in bus and "new_with_virtio_net" in bus,
    "VirtIO-Net modern PCI identity is fixed": "VIRTIO_VENDOR_ID: u16 = 0x1AF4" in virtio and "VIRTIO_NET_DEVICE_ID: u16 = 0x1041" in virtio,
    "Default backend is explicit link-down/offline": "pub struct OfflineVirtioNetBackend" in virtio and "fn link_up(&self) -> bool { false }" in virtio,
    "ACPI resources and routing include VirtIO": "GUEST_VIRTIO_NET_BAR0_BASE" in firmware and "VIRTIO_NET_IRQ" in firmware and "_PRT" in firmware,
    "Android UI states NVMe / VirtIO-Net / GPU deferred": all(x in activity for x in ["NVMe 系统盘", "VirtIO-Net 网络", "GPU 暂缓"]),
    "Profile document records no working host network": "OfflineVirtioNetBackend" in profile and "does not implement Android user-mode NAT" in profile,
    "Default machine probe now routes DiskDepot Kotlin devices into NVMe": "probe_default_hardware_profile" in machine and "JniVirtualBlockDevice" in (ROOT / "native/src/jni_block_device.rs").read_text(encoding="utf-8"),
    "Guest machine probe checks NVMe LBA0 and default VirtIO identity": all(x in machine for x in ["read_sectors(0", "NVMe PCI 身份不匹配", "VirtIO-Net PCI 身份不匹配", "PRP DMA"]),
    "NVMe Create I/O CQ/SQ encode CDW10 and CDW11 using controller field layout": all(x in machine for x in ["build_create_io_cq_command", "build_create_io_sq_command", "0x0003_0001", "0x0000_0003", "0x0001_0001", "nvme_create_queue_admin_commands_encode_cdw10_cdw11_and_cdw12_correctly"]),
    "NVMe probe validates Admin and I/O completion CIDs and statuses": all(x in machine for x in ["admin_cid != command_cid", "admin_status != 0", "completion_cid != 3", "status != 0"]),
    "App build version is Dev 0.9.9": "versionCode = 18" in gradle and 'versionName = "0.9.9-jitara-dev"' in gradle,
}
failed = [name for name, ok in checks.items() if not ok]
for name, ok in checks.items():
    print(f"{'PASS' if ok else 'FAIL'} {name}")
if failed:
    print(f"{len(failed)} default hardware profile check(s) failed", file=sys.stderr)
    sys.exit(1)
print(f"Default virtual hardware profile checks: {len(checks)}/{len(checks)} passed")
print("Scope: static source/document consistency; not Rust compilation, Windows driver loading, network connectivity, or Windows boot.")
