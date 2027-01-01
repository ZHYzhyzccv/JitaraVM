# JitaraVM Dev 0.9.1 — Validation Report

## Changes in this increment

- Made `JournalOverlay.close()` synchronized and idempotent. Access after close is explicitly rejected by the common usability guard.
- Optimized last-writer-wins extent overlap discovery in both live writes and journal recovery by using `floorEntry(start)` plus `tailMap(start, false)`, avoiding a duplicate scan of an extent keyed exactly at the replacement start.
- Removed a duplicate `FileChannel.close()` call in `Qcow2BlockReader.close()`.
- Added a deterministic randomized model test: 240 overlapping sector writes are applied to a small virtual disk, with intermittent flush/close/reopen recovery. Random readbacks are compared during the run, and the final recovered virtual disk is compared byte-for-byte against a reference byte array.
- Updated app version metadata to `0.9.1-jitara-dev` / versionCode 9.

## Executed validation

| Check | Result | Scope |
|---|---|---|
| `tools/qcow2-tests/run.sh` | **35/35 passed** | JVM tests for QCOW2 subset reader, RAW reader, Disk I/O benchmark, virtual block-device contract, COW overlay, randomized recovery |
| `tools/android-stubs/compile_diskdepot.sh` | **Passed** | Kotlin type-check against minimal Android API stubs; not Android Gradle compilation |
| `scripts/verify_stage1d_samples.sh` | **Passed** | Static ELF64/AArch64 header checks for three packaged samples; does not execute the samples |

## Environment limitations

The current environment does not provide Android SDK/NDK, Gradle, Rust/Cargo, or a connected ARM64 Android device. Therefore this increment has **not** been validated by:

- Android Gradle APK build or installation;
- Rust compilation or Cargo unit tests;
- ARM64 Android execution;
- UI rendering, JIT permission behavior, or sustained-performance measurement.

## Functional boundaries that remain

- Kotlin `VirtualBlockDevice` adapters and the Rust `BlockDevice` trait are separate and do not yet share a JNI block-I/O ABI.
- Neither block-device implementation is connected to a Guest NVMe controller.
- QCOW2 remains a restricted read-only subset; encrypted/compressed images, backing chains, external data files, extended L2 and snapshot selection are unsupported.
- `JournalOverlay` is a Jitara-specific application-layer COW journal, not a standard QCOW2 writer.
- Complete Guest ARMv8 EL1/system-register effects, stage-1 MMU, exception/interrupt model, multicore consistency, UEFI/ACPI/GIC/PCIe/NVMe/USB/display/network/audio devices, Windows boot manager integration and Windows 10/11 ARM64 boot are not implemented.
- No native-vs-guest performance ratio is claimed.
