# JitaraVM Dev 0.9.3 — Validation Report

## Changes

- Added a transport-neutral bounded NVMe software-controller model in `native/src/nvme.rs`.
- Connected the model to the Rust `BlockDevice` trait and the existing native RAW registry through `nativeProbeNvmeModel`.
- Added app-side NVMe queue-model self-test for DiskDepot-managed RAW/IMG/BIN images. The test opens the image read-only, uses isolated 2 MiB `LinearGuestMemory`, performs Identify and I/O queue setup, reads LBA 0 through PRP, and compares the Guest test buffer against the RAW backend.
- Tightened NVMe field/status handling: transport-specific CQ IV must be zero when no transport binding exists; Number of Queues uses Command Sequence Error after queue creation and rejects reserved `0xFFFF` requests; VWC Set/Get is rejected when VWC is not advertised; SQ deletion refuses to discard pending commands.
- Added source-level tests for vector-zero interrupt sink, IV rules, feature behavior, queue deletion, FUA, PRP preflight, shutdown and end-to-end model behavior.

## Checks executed in this environment

- `./tools/qcow2-tests/run.sh`: **37/37 passed**.
- `./tools/android-stubs/compile_diskdepot.sh`: **passed** (Kotlin type-check against minimal Android API stubs; not an Android Gradle build).
- `python3 ./tools/verify_native_block_abi.py`: **passed** (7 Kotlin declarations / Rust exports; static symbol consistency only).
- `./scripts/verify_stage1d_samples.sh`: **3/3 AArch64 ELF static checks passed**. This verifies file/encoding metadata only; it does not execute the generated code.
- Source archive integrity: checked with `unzip -t` after packaging.

## Not executed / not verified

- The environment has no `rustc`, `cargo` or `rustfmt`; the **44 Rust NVMe unit tests in source were not run**, and the Rust crate was not compiled.
- No Android SDK/NDK or Gradle installation is available; no APK was built.
- No ARM64 Android device is attached; JNI execution, native JIT execution and the NVMe app diagnostic were not run on-device.
- No Windows 10/11 ARM64 image was booted.

## Capability boundary

The NVMe software model is connected to a RAW `BlockDevice` only inside a diagnostic with isolated `LinearGuestMemory`. It is not connected to a Guest CPU, real Guest RAM/MMU, PCI configuration space/BAR, PCIe transport, GICv3/MSI-X, or Windows storage drivers. QCOW2 remains a limited Kotlin read-only subset and JournalOverlay remains an application-layer sidecar; neither is attached to this NVMe model.

JitaraVM remains **pre-alpha** and cannot boot complete Windows 10/11 ARM64. No 90% native-performance claim is made.
