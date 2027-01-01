# JitaraVM — Product and Engineering Roadmap

## Product identity

- Product: **JitaraVM**.
- Internal local disk repository feature: **DiskDepot** (磁盘仓).
- CPU subsystem: Jitara Turbo Engine.
- Memory subsystem: Jitara SoftMMU.
- Storage parser/block abstraction: Jitara Universal Disk Engine.
- Android package and JNI namespace intentionally remain `com.droidwin.arm64` during the migration to avoid breaking existing native symbols and app data.

## Target

A full-system ARM64 software virtual machine for Windows 10 ARM64 and Windows 11 ARM64 on ordinary Android ARM64 devices. CPU execution is intended to use ARM64-to-ARM64 native DBT/JIT, with guest privileged state and guest memory translation maintained in software.

Non-goals and exclusions: Root, KVM, Android Hypervisor, QEMU TCG/runtime, remote execution, cloud PC, WebView simulation, proot, and container dependencies.

## Current inherited implementation

- Android Kotlin UI and Rust/JNI native library.
- Stage1D AArch64 instruction subset and native lowering.
- Selected AdvSIMD/FP16 paths and BL/BLR/RET test paths.
- Static AArch64 ELF runner and performance probes.
- Software SMC page invalidation tests.
- SAF external image registration.

## Newly implemented in this increment

- App display name and UI identity changed to JitaraVM while package/JNI names stay stable.
- Light gray/white minimal Android screen with large rounded cards and pill-shaped buttons.
- DiskDepot external-reference and app-private managed-import modes.
- Managed import uses a staging transaction directory, streamed copy, SHA-256, known-size verification, file sync, manifest write and same-filesystem directory rename.
- Managed disk startup recovery scans committed manifests and reconstructs missing preference index entries.
- Managed disk deletion is constrained by canonical path checks; external source files are never deleted.
- Existing Stage1D image preferences are decoded with backwards-compatible defaults.
- Native file-header checker accepts `.img`, `.raw`, and `.bin` as RAW-like names plus QCOW2 v2/v3 headers.
- Other requested disk formats are recognized/catalogued in the UI but are not yet parsed or writable.

## Dev 0.8.0 storage increment

- Read-only QCOW2 v2/v3 reader for the documented standalone subset.
- Local RAW/QCOW2 I/O diagnostic benchmark.
- Experimental SHA-256-bound append-only JournalOverlay with recovery, checksums and exclusive locking.
- DiskDepot-managed readable-disk factory, overlay view probe and orphan transaction cleanup.

## Dev 0.9.0 storage increment

- Unified Kotlin `VirtualBlockDevice` contract for RAW/QCOW2 read-only base adapters and writable JournalOverlay view.
- Extent-indexed JournalOverlay, last-writer-wins splitting, restart reconstruction, and coalesced payload reads.
- QCOW2 active L1 cache up to 8 MiB and L2 LRU cache with a 16 MiB byte budget.
- DiskDepot first/last sector diagnostics and COW virtual-view benchmark.
- Rust RAW backend implements a native `BlockDevice` trait; Dev 0.9.2 connects managed RAW images through `DeviceRegistry` and JNI. Kotlin QCOW2 and JournalOverlay are still outside the bridge.

## Not implemented yet

1. Full ARM64 ISA coverage, complete register allocator, optimizing/tiered compiler, robust trace/superblock optimizer and multicore-safe TB reclamation.
2. Full Windows-compatible guest EL1, system-register side effects, exception/interrupt model, page table walker, multi-vCPU Software MMU and host-protected SMC.
3. UEFI/ACPI/GICv3/PSCI/Timer platform and Windows boot manager/kernel loading.
4. PCIe, NVMe, xHCI/HID, display/GOP, network and audio device models.
5. Guest PCI / physical memory / NVMe DMA. Dev 0.9.5 adds a one-bus ECAM router, fixed GuestRam shared by GuestSystemBus and NVMe PRP DMA, fixed BAR0 routing and an end-to-end RAW READ diagnostic. Next steps: connect the A64 Guest CPU memory path to GuestSystemBus, implement a real ARM64 Stage-1 page-table walker and access-fault handling, then add GIC/MSI-X and a general PCI resource/bridge model. This remains a software bus prototype, not a Windows-visible PCIe transport. Kotlin QCOW2/JournalOverlay remain outside the native bridge. Additional VHD/VHDX, VDI, VMDK, QED, legacy and encrypted-format adapters remain unfinished.
6. DiskDepot SQLite index, external-capacity storage tier, full snapshot/overlay UX, overlay merge/compaction and dependency-chain management.
7. Guest-path async block I/O/cache implementation and device-level persistence tests.
8. Vulkan-backed accelerated guest graphics and Windows guest GPU driver path.

## Engineering gates

- Never label extension recognition as parser support.
- Never label header validation as a successful boot test.
- Every JIT optimization must pass semantic differential tests and AArch64 device tests.
- No generated host code may run from writable+executable memory simultaneously.
- Host page size and guest page size must be tracked separately (4 KiB/16 KiB compatibility).
- Disk flush/barrier semantics and crash consistency take precedence over benchmark scores.
- Measure cold start, JIT warm-up, sustained CPU, memory, disk, graphics and thermal behavior separately.
- Report only measured performance; 90% host CPU performance remains a target, not a current result.

## Current build/verification environment

The source archive is prepared for Android Studio/Gradle and Android NDK/Rust builds. This work session does not include Gradle, Cargo/Rust, Android SDK/NDK or an Android ARM64 device. Therefore APK compilation and device-side execution are not claimed as verified in this increment.


## Dev 0.9.1 storage hardening

- JournalOverlay has synchronized, idempotent close behavior and rejects access after close.
- Extent update/recovery avoids a duplicate overlap scan for an extent keyed exactly at the replacement start.
- A deterministic 240-operation randomized model test checks overlapping writes, periodic persistence/reopen recovery, and full virtual-disk equality against a reference image.
- QCOW2 reader close path is simplified to a single channel close.
- Validation: 35 JVM storage tests and DiskDepot Kotlin API-stub type-check pass. Android APK, Rust/Cargo and ARM64 device tests remain unverified.


## Dev 0.9.2 native RAW/JNI integration

- Added Rust `DeviceRegistry` with per-handle serialized lifecycle and descriptor ownership.
- Added bounded JNI block-device ABI and Kotlin `NativeRawBlockDevice` adapter.
- Added DiskDepot native RAW diagnostic action for first/last sector reads.
- Kotlin adapter tests cover unaligned reads, bounded multi-call transfer, range errors, error propagation and close behavior.
- Still not implemented: native QCOW2 adapter, shared native COW format, Guest NVMe queues/controller, guest DMA/PRP mapping and interrupt completion.

## Dev 0.9.3 NVMe model milestone

The bounded controller core now exercises Admin and one I/O queue pair, Identify, PRP DMA, NVM READ/WRITE/FLUSH, queue lifecycle and shutdown against the native RAW block contract. The model remains transport-neutral and uses a separate linear test RAM. Remaining work: integrate with a production Guest RAM/SoftMMU pin-and-translate API, PCI configuration/BAR mapping, GICv3/MSI-X, multiple queues, and guest CPU submission/execution.


## Dev 0.9.6 platform milestone

The five previously identified software integration areas now have a connected, bounded bring-up path: (1) Guest CPU fetch/data → Stage-1 MMU → GuestSystemBus; (2) 4 KiB ARM64 Stage-1 subset with TLB/ASID and permission checks; (3) EL0/EL1 exception entry/ERET including banked SP and IRQ/FIQ/SError vectors; (4) single-CPU GICv3 + Generic Timer PPI and NVMe SPI completion path; (5) ACPI platform tables, PCIe root bridge resource declaration, PSCI conduit and EFI memory descriptor data. See `docs/GUEST_PLATFORM_INTEGRATION.md`.

Remaining critical work: retarget the Native JIT runner to GuestMachine/GuestSystemBus/MMU; expand the interpreter/JIT to the full Windows-required A64 subset; implement a general PCIe topology and MSI/MSI-X/ITS; add IOMMU/real DMA protections; integrate EDK2 or a real ARM64 UEFI implementation with EFI System Table/Boot Services/GOP/Block I/O; then test UEFI Shell, Windows PE and actual Windows 10/11 ARM64 boot.
