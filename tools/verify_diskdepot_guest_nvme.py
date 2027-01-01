#!/usr/bin/env python3
"""Static checks for the DiskDepot -> JNI -> GuestMachine -> NVMe bridge."""
from pathlib import Path
import sys

ROOT = Path(__file__).resolve().parents[1]
lib_rs = (ROOT / "native/src/lib.rs").read_text(encoding="utf-8")
jni_rs = (ROOT / "native/src/jni_block_device.rs").read_text(encoding="utf-8")
machine_rs = (ROOT / "native/src/machine.rs").read_text(encoding="utf-8")
bridge_kt = (ROOT / "app/src/main/java/com/droidwin/arm64/NativeBridge.kt").read_text(encoding="utf-8")
activity_kt = (ROOT / "app/src/main/java/com/droidwin/arm64/MainActivity.kt").read_text(encoding="utf-8")
repo_kt = (ROOT / "app/src/main/java/com/droidwin/arm64/DiskDepotRepository.kt").read_text(encoding="utf-8")
virtio_rs = (ROOT / "native/src/virtio_net.rs").read_text(encoding="utf-8")

checks = {
    "JNI block adapter is part of the native crate": "mod jni_block_device;" in lib_rs,
    "JNI export accepts Kotlin VirtualBlockDevice and invokes GuestMachine probe": all(x in lib_rs for x in ["nativeProbeDefaultGuestMachine", "JniVirtualBlockDevice::from_java", "machine::probe_default_hardware_profile"]),
    "JNI adapter holds Java object while native BlockDevice lease exists": all(x in jni_rs for x in ["JavaVM", "GlobalRef", "new_global_ref", "io_lock"]),
    "JNI adapter reads sector geometry and write capability": all(x in jni_rs for x in ["getCapacityBytes", "getLogicalSectorSize", "getWritable", "validate_geometry"]),
    "JNI adapter routes sector reads through Kotlin readAt": all(x in jni_rs for x in ["readAt", "(J[BII)I", "convert_byte_array"]),
    "JNI adapter routes writes and durability to Kotlin format layer": all(x in jni_rs for x in ["writeAt", "(J[BII)V", '"flush", "()V"']),
    "JNI adapter preserves read-only base semantics": "if !self.geometry.writable { return Err(BlockError::ReadOnly); }" in jni_rs,
    "GuestMachine probe constructs the default hardware profile": "GuestMachine::new(disk.clone(), MachineConfig::default())" in machine_rs,
    "GuestMachine probe enumerates NVMe and VirtIO-Net PCI identities": all(x in machine_rs for x in ["NVMe PCI 身份不匹配", "VirtIO-Net PCI 身份不匹配", "VIRTIO_NET_DEVICE_ID"]),
    "GuestMachine probe executes Admin/I/O queue reads through NVMe PRP DMA": all(x in machine_rs for x in ["NVMe Admin SQ", "NVMe I/O SQ", "PRP DMA", "read_sectors(0"]),
    "GuestMachine probe keeps default VirtIO backend explicitly offline": "OfflineVirtioNetBackend" in machine_rs and "link-down" in machine_rs,
    "Kotlin NativeBridge exposes the VirtualBlockDevice probe": "nativeProbeDefaultGuestMachine(disk: VirtualBlockDevice)" in bridge_kt,
    "MainActivity opens base disks and JournalOverlay through the same NVMe probe": all(x in activity_kt for x in ["runDefaultGuestHardwareProbe", "DiskDepotRepository.openManagedBlockDevice(this, managedPath, overlay?.overlayPath)", "NativeBridge.nativeProbeDefaultGuestMachine(disk)", "runDefaultGuestHardwareProbe(overlay)"]),
    "DiskDepot shared open path supports RAW and QCOW2 readers": all(x in repo_kt for x in ['"RAW", "IMG", "BIN"', '"QCOW2" -> Qcow2BlockReader.open(file)']),
    "VirtIO device identity remains modern network class": all(x in virtio_rs for x in ["VIRTIO_VENDOR_ID: u16 = 0x1AF4", "VIRTIO_NET_DEVICE_ID: u16 = 0x1041"]),
}

failed = [name for name, ok in checks.items() if not ok]
for name, ok in checks.items():
    print(f"{'PASS' if ok else 'FAIL'} {name}")
if failed:
    print(f"{len(failed)} DiskDepot/NVMe bridge check(s) failed", file=sys.stderr)
    sys.exit(1)
print(f"DiskDepot -> Guest NVMe bridge checks: {len(checks)}/{len(checks)} passed")
print("Scope: static source wiring only; not Cargo compilation, JNI runtime, Android execution or Windows boot.")
