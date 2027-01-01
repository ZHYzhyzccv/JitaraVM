# JitaraVM Dev 0.9.0 — Validation Report

## Implemented in source

- Added a unified Kotlin `VirtualBlockDevice` contract: logical sector size, capacity/sector count, read-only or writable capability, byte/sector reads and writes, and explicit flush.
- RAW and QCOW2 base adapters now implement the common interface and remain read-only. RAW and QCOW2 images must expose a 512-byte-aligned virtual capacity for block-device use.
- `JournalOverlay` implements the writable interface while preserving the original base image.
- Replaced one-HashMap-entry-per-sector JournalOverlay indexing with a last-writer-wins extent map. Overlapping writes split extents correctly; recovery rebuilds the same map.
- Coalesced adjacent journal payload reads, removing per-sector temporary byte arrays and reducing positional reads for contiguous extents.
- Added extent/read-segment diagnostics.
- Added QCOW2 L1-table caching (up to 8 MiB) and a byte-bounded 16 MiB L2 LRU cache; table-entry reads avoid per-entry `ByteBuffer` allocation.
- Added DiskDepot UI actions for unified block-device geometry/first-last sector inspection and COW virtual-view read benchmarking.
- Added a Rust `BlockDevice` trait and a common first-sector probe used by the RAW JNI diagnostic. It remains separate from the Kotlin adapter and is not connected to Guest NVMe.

## Executed checks

- `tools/qcow2-tests/run.sh`: **33/33 JVM storage tests passed**.
- `tools/android-stubs/compile_diskdepot.sh`: DiskImage, QCOW2 reader, unified block-device interface, JournalOverlay, DiskDepot repository and I/O benchmark type-checked against minimal Android API stubs.
- `scripts/verify_stage1d_samples.sh`: three packaged AArch64 ELF samples passed ELF64/AArch64 static header checks.

## Not performed / not claimed

- No Android Gradle APK build: Gradle and Android SDK/NDK are not installed in this environment.
- No Rust/Cargo test run: Rust toolchain is not installed. The new Rust `BlockDevice` trait and JNI call-site modification are source changes only and still require Cargo compilation/tests.
- No Android ARM64 device execution or UI validation.
- The unified Kotlin block interface is not connected to the native Rust backend or a Guest NVMe controller.
- The QCOW2 parser remains a restricted read-only subset; no compressed clusters, encryption, backing files, external data files, extended L2 entries or snapshot selection.
- JournalOverlay remains a Jitara-specific sidecar and is not a standard QCOW2 writer.
- Full Guest EL1/MMU/exception/interrupt model, UEFI/ACPI/GICv3/PCIe/NVMe/GOP device chain, Windows Boot Manager and Windows 10/11 ARM64 boot are not implemented.
- No Windows boot capability or native performance percentage is claimed.

## Test scope

The JVM tests exercise parser bounds, RAW/QCOW2 adapter behavior, L1/L2 cache behavior, last-writer-wins extent splitting, reopen recovery, checksums, identity binding, exclusive locking, block-sector operations and local COW read benchmarks. They are storage component tests, not Android device or Windows Guest integration tests.
