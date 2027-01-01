# JitaraVM Dev 0.8.0 — Validation report

## Implemented in source

- Read-only QCOW2 v2/v3 reader for the documented conservative subset.
- Bundled `examples/disk_reader_demo.qcow2`, a tiny explicitly non-bootable QCOW2 fixture for testing import, parser and LBA0 inspection.
- RAW and QCOW2 local disk read diagnostics.
- Jitara JournalOverlay append-only COW sidecar, exact base SHA-256/capacity binding, record checksums, partial-tail recovery, and exclusive file locking, busy-overlay-safe deletion.
- DiskDepot managed-disk reader factory and stale temporary/orphan overlay cleanup. DiskDepot refuses to delete a journal while an exclusive session lock is held.
- UI entry for reading an overlay-backed virtual view; UI copy explicitly states it is not Guest NVMe or Windows boot.

## Executed checks

- `tools/qcow2-tests/run.sh`: 28/28 JVM tests passed.
- `tools/android-stubs/compile_diskdepot.sh`: DiskImage, QCOW2 reader, overlay and DiskDepot repository type-checked against minimal Android API stubs.
- `scripts/verify_stage1d_samples.sh`: 3 packaged AArch64 ELF files passed static ELF64/AArch64 header checks. This is not execution.

## Not performed / not claimed

- No Android Gradle APK build: Gradle and Android SDK/NDK are unavailable in this environment.
- No Rust/Cargo unit tests: Rust toolchain is unavailable.
- No ARM64 Android device execution or UI validation.
- JournalOverlay and Kotlin readers are not connected to native Guest NVMe.
- Full Guest EL1/MMU/exception/interrupt model, UEFI/ACPI/GICv3/PCIe/NVMe/GOP device chain, Windows Boot Manager and Windows 10/11 ARM64 boot are not implemented.
- No native Windows performance result or 90% performance claim.

## Sunday demonstration scope

Dev 0.8.0 is a demonstrable Android source prototype and local disk-storage diagnostic increment. It is not a bootable Windows VM and must not be presented as one.
