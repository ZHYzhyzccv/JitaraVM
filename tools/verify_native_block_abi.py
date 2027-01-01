#!/usr/bin/env python3
"""Static consistency check for Kotlin NativeBridge declarations and Rust JNI exports."""
from pathlib import Path
import re
import sys

ROOT = Path(__file__).resolve().parents[1]
kotlin = (ROOT / "app/src/main/java/com/droidwin/arm64/NativeBridge.kt").read_text(encoding="utf-8")
rust = (ROOT / "native/src/lib.rs").read_text(encoding="utf-8")
block_device = (ROOT / "native/src/block_device.rs").read_text(encoding="utf-8")
wrapper = (ROOT / "app/src/main/java/com/droidwin/arm64/NativeRawBlockDevice.kt").read_text(encoding="utf-8")
repo = (ROOT / "app/src/main/java/com/droidwin/arm64/DiskDepotRepository.kt").read_text(encoding="utf-8")
activity = (ROOT / "app/src/main/java/com/droidwin/arm64/MainActivity.kt").read_text(encoding="utf-8")

methods = [
    "nativeOpenRawBlockDevice",
    "nativeReadBlockSectors",
    "nativeWriteBlockSectors",
    "nativeFlushBlockDevice",
    "nativeCloseBlockDevice",
    "nativeGetLastBlockDeviceError",
    "nativeProbeNvmeModel",
    "nativeProbeDefaultGuestMachine",
]
errors = []
for method in methods:
    if not re.search(r"external\s+fun\s+" + re.escape(method) + r"\s*\(", kotlin):
        errors.append(f"Kotlin declaration missing: {method}")
    symbol = "Java_com_droidwin_arm64_NativeBridge_" + method
    if symbol not in rust:
        errors.append(f"Rust JNI export missing: {symbol}")

if "F_DUPFD_CLOEXEC" not in block_device:
    errors.append("native block backend does not duplicate the incoming FD")
if "MAX_JNI_BLOCK_TRANSFER: usize = 1024 * 1024" not in rust:
    errors.append("1 MiB native transfer bound missing")
write_fn = rust.find("Java_com_droidwin_arm64_NativeBridge_nativeWriteBlockSectors")
length_check = rust.find("env.get_array_length(&input)", write_fn)
array_copy = rust.find("env.convert_byte_array(&input)", write_fn)
if write_fn < 0 or length_check < 0 or array_copy < 0 or length_check > array_copy:
    errors.append("JNI write must check Java array length before copying it")
if "ParcelFileDescriptor.MODE_READ_ONLY" not in wrapper:
    errors.append("Kotlin managed adapter must open the base image read-only")
if "openManagedNativeRawBlockDevice" not in repo:
    errors.append("DiskDepot native RAW factory is missing")
if "inspectManagedNativeRawBackend" not in activity:
    errors.append("MainActivity native RAW diagnostic action is missing")

nvme = (ROOT / "native/src/nvme.rs").read_text(encoding="utf-8")
if "probe_block_device_through_nvme" not in nvme or "PRP" not in nvme or "ADMIN_IDENTIFY" not in nvme:
    errors.append("NVMe queue/PRP model integration is missing")
if "runDefaultGuestHardwareProbe" not in activity or "nativeProbeDefaultGuestMachine" not in activity:
    errors.append("MainActivity default GuestMachine NVMe + VirtIO probe action is missing")
jni_backend = (ROOT / "native/src/jni_block_device.rs").read_text(encoding="utf-8")
if not all(x in jni_backend for x in ["getCapacityBytes", "getLogicalSectorSize", "getWritable", "readAt", "writeAt", "flush", "JByteArray"]):
    errors.append("JNI VirtualBlockDevice adapter is missing Kotlin sector read/write/flush paths")
if "probe_default_hardware_profile" not in (ROOT / "native/src/machine.rs").read_text(encoding="utf-8"):
    errors.append("default GuestMachine profile probe is missing")
if errors:
    print("Native block ABI static check FAILED")
    for error in errors:
        print(" -", error)
    sys.exit(1)
print("Native block ABI static consistency check: PASS (8 Kotlin declarations / Rust exports)")
print("Scope: source consistency only; not Rust compilation, APK build or device execution.")
