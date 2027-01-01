# JitaraVM Dev 0.9.2 — Validation Report

## Increment scope

Dev 0.9.2 connects DiskDepot-managed RAW/IMG/BIN images to the Rust positioned-I/O backend through a JNI handle registry. Kotlin `NativeRawBlockDevice` implements the shared `VirtualBlockDevice` contract as a read-only managed-base adapter. The Rust registry duplicates the incoming descriptor, allocates a positive handle, serializes I/O/close per handle and exposes open/read/write/flush/close/error JNI methods. Single JNI transfers are limited to 1 MiB.

The app adds a diagnostic action for reading the first and last logical sectors of a managed RAW image through JNI. JNI write requests check the Java array length before making a Rust-side copy and reject requests above the 1 MiB bound. This remains a diagnostic storage path; it is not attached to Guest NVMe.

## Executed validation

| Check | Result | Scope |
|---|---|---|
| `tools/qcow2-tests/run.sh` | **37/37 passed** | JVM tests for QCOW2 subset reader, RAW reader, Disk I/O benchmark, Kotlin `VirtualBlockDevice`, JournalOverlay, randomized recovery and Native RAW adapter behavior |
| `tools/android-stubs/compile_diskdepot.sh` | **Passed** | Kotlin type-check against minimal Android/ParcelFileDescriptor API stubs; not Android Gradle compilation |
| `tools/verify_native_block_abi.py` | **Passed** | Static consistency between six Kotlin external declarations, six Rust JNI export names, and key lifecycle/bounds integration points |
| `scripts/verify_stage1d_samples.sh` | **3/3 passed** | Static ELF64/AArch64 metadata checks for packaged NEON, FP16 and call-chain samples; no machine code execution implied |
| JNI write pre-allocation guard | **Static check passed** | Checker verifies Java array length is validated before copying into Rust memory |
| ZIP integrity | **Passed** | Final archive passed `unzip -t` |

## Not executed / not claimed

The environment does not provide Rust/Cargo, Gradle, Android SDK/NDK or an Android ARM64 test device. Therefore this increment has **not** been validated by:

- Rust compilation or `cargo test`, including the two new `DeviceRegistry` unit tests;
- Android Gradle APK build, install or launch;
- execution of the new JNI functions on an Android device;
- visual rendering or interaction testing of the added MainActivity action;
- performance benchmarking of native JNI I/O on device.

The static JNI checker validates name/ABI wiring in source only. It does not substitute for native compilation or device execution.

## Functional boundaries

- The native JNI bridge currently opens regular-file RAW/IMG/BIN data only. It does not parse QCOW2; the supported QCOW2 subset remains a Kotlin read-only reader.
- `NativeRawBlockDevice` opens managed base images read-only. Rust supports writes only when a caller supplies a read/write FD, but the current DiskDepot adapter deliberately does not expose base-image writes.
- The Kotlin JournalOverlay remains an application-layer `.jovl` format and is not connected to the native registry.
- No Guest NVMe controller, MMIO registers, Admin/I/O queues, doorbells, PRP/SGL guest DMA, completion queues, interrupt delivery or Guest FLUSH command path exists.
- Complete Guest ARMv8 EL1/system-register effects, stage-1 MMU, exceptions/interrupts, multi-vCPU consistency, UEFI/ACPI/GIC/PCIe/NVMe/USB/display/network/audio devices and Windows boot manager/kernel loading remain unfinished.
- No Windows 10/11 ARM64 boot capability and no native-vs-guest performance ratio are claimed.
