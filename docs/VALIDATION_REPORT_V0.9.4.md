# JitaraVM Dev 0.9.4 — Validation Report

## Changes

- Added `native/src/pci_nvme.rs`, a bounded PCI Type-0 configuration header and 64-bit non-prefetchable BAR0 software wrapper around the NVMe controller.
- Modeled the experimental vendor/device ID, NVMe mass-storage class code, BAR sizing, Memory Space Enable and Bus Master Enable.
- Routed `nativeProbeNvmeModel` through PCI config assignment and BAR0 before controller setup, Admin queue commands, I/O queue commands and the LBA 0 PRP read.
- Added bus-master gating for queue doorbell writes and BAR address/width validation.
- Added PRP data-segment alias detection to reject repeated or overlapping Guest-physical ranges before any DMA transfer.
- Added zero-valued reads for reserved/unimplemented optional controller registers in the supported 32-bit register path.

## Checks executed in this environment

- `./tools/qcow2-tests/run.sh`: **37/37 passed**.
- `./tools/android-stubs/compile_diskdepot.sh`: **passed** (Kotlin type-check against minimal Android API stubs; not an Android Gradle build).
- `python3 ./tools/verify_native_block_abi.py`: **passed** (7 Kotlin declarations / Rust exports; static symbol consistency only).
- `python3 ./tools/verify_nvme_software_wiring.py`: **9/9 passed** (static source wiring only; not a Rust compile or PCIe runtime test).
- `./scripts/verify_stage1d_samples.sh`: **3/3 AArch64 ELF static checks passed**. This verifies file/encoding metadata only; it does not execute the generated code.
- Source archive integrity: checked with `unzip -t` after packaging.

## Not executed / not verified

- The environment has no `rustc`, `cargo` or `rustfmt`; the **47 NVMe + 5 PCI-wrapper Rust unit tests in source were not run**, and the Rust crate was not compiled.
- No Android SDK/NDK or Gradle installation is available; no APK was built.
- No ARM64 Android device is attached; JNI execution, native JIT execution and the in-app PCI/NVMe diagnostic were not run on-device.
- No Windows 10/11 ARM64 image was booted.

## Capability boundary

The PCI Type-0 configuration header and BAR0 are only software wrappers exercised inside an isolated diagnostic. There is no Guest PCI root complex, ECAM routing, Guest BAR mapping, PCIe link/transport, real Guest RAM/MMU DMA translation, GIC/MSI-X, Guest CPU command submission or Windows storage-driver integration. The diagnostic uses a 2 MiB `LinearGuestMemory` and a temporary read-only RAW native block handle.

NVMe supports only the bounded subset documented in [`NVME_CONTROLLER_MODEL.md`](NVME_CONTROLLER_MODEL.md). QCOW2 remains a limited Kotlin read-only subset and JournalOverlay remains an application-layer sidecar; neither is attached to this NVMe model.

JitaraVM remains **pre-alpha** and cannot boot complete Windows 10/11 ARM64. No 90% native-performance claim is made.
