## Dev 0.9.9

- Added `JniVirtualBlockDevice`, which retains a Kotlin `VirtualBlockDevice` global reference and maps its `readAt`, `writeAt`, and `flush` operations into Rust's sector-based `BlockDevice` interface. Kotlin remains the resource owner and closes the DiskDepot object after the native probe/session returns.
- Added `nativeProbeDefaultGuestMachine(VirtualBlockDevice)`: constructs the actual default GuestMachine around the provided DiskDepot backend, enumerates NVMe at 00:01.0 and modern VirtIO-Net at 00:02.0, checks the offline VirtIO link state, creates NVMe Admin/I/O queues and verifies an NVMe READ LBA0 via GuestSystemBus and PRP DMA against the same Kotlin backend.
- Updated the Android diagnostic action to open DiskDepot's common `VirtualBlockDevice` path, enabling RAW/IMG/BIN and QCOW2 base images to use the same native NVMe probe path. Existing JournalOverlay can also be passed through the same interface; MainActivity now adds a Guest NVMe probe action on each COW overlay card and opens the base + overlay virtual view.
- Kept the hardware defaults unchanged: NVMe system disk, VirtIO-Net network device, GPU disabled/deferred. The default VirtIO backend remains offline/link-down; this increment does not add host networking or claim Internet access.
- Added explicit NVMe Admin Create I/O CQ/SQ command builders using the controller's real CDW10/CDW11 layout (QID/QSIZE vs PC/IEN/IV and CQID/PC), with regression assertions; the probe now checks each Admin Completion CID/status as well as the I/O completion CID/status.
- Added a dedicated source-wiring validator and machine probe test for DiskDepot → JNI → Rust BlockDevice → GuestMachine → NVMe → Guest RAM data equality.
- Updated Android metadata to `0.9.9-jitara-dev` (versionCode 18).
- Boundary: this validates the storage/device integration path, not Windows boot. The Guest CPU remains a bounded interpreter, the Stage1D Native JIT is not retargeted, the network backend remains offline, and EDK2/EFI Boot Services and Windows boot hand-off are still absent.

# JitaraVM Changelog

## Dev 0.9.8

- Fixed a missing Rust import in `native/src/machine.rs` for `VirtioNetPciFunction` and `OfflineVirtioNetBackend`, required by the default GuestMachine construction path.
- Extended `tools/verify_virtio_net.py` to explicitly check that the GuestMachine constructor imports and instantiates the VirtIO-Net PCI device with the documented offline backend.
- Added `docs/VIRTUAL_HARDWARE_PROFILE.md` as the authoritative default device contract: NVMe system disk, modern VirtIO-Net PCI NIC, GPU disabled/deferred.
- Refreshed the validation report, README status and delivery notes; corrected the VirtIO static-check count and clarified that the network device model is link-down without NAT/DHCP/DNS and Windows Guest driver installation.
- Updated Android version metadata to `0.9.8-jitara-dev` (versionCode 17).
- Validation in this environment: 37/37 JVM storage tests; DiskDepot Kotlin stub type-check; Rust lexical delimiter check 23/23; Guest platform wiring 17/17; Guest PCI/RAM/NVMe wiring 18/18; Native Block ABI check 7/7; VirtIO-Net wiring check 17/17; AArch64 ELF static checks 3/3; Android XML 4/4; version/logo/profile checks 9/9.
- Not validated: Rust/Cargo compilation and unit tests, Android Gradle APK build, Android ARM64 runtime/JNI execution, Windows VirtIO driver loading, Internet connectivity, EDK2 boot or Windows 10/11 ARM64 boot.
- Boundary: this remains pre-alpha and not Windows-bootable. GuestMachine uses a bounded interpreter subset; Stage1D Native JIT is not retargeted. The default VirtIO-Net backend is Offline/link-down; GPU remains disabled.

## Dev 0.9.7

- Fixed the default guest hardware profile to NVMe system disk + modern VirtIO-Net PCI NIC; GPU remains deliberately disabled until the VM core is complete.
- Added a bounded modern VirtIO-Net PCI function at 00:02.0 (`1AF4:1041`) with vendor capabilities, VERSION_1/MAC/STATUS negotiation, RX/TX split virtqueues, descriptor-chain validation, bounded Guest DMA, TX/RX processing and used-ring completion.
- Added level-held GIC SPI signaling for VirtIO PCI INTx; the device deasserts its line when the guest reads the ISR. Added firmware `_PRT` entries for NVMe and VirtIO INTA routing and DSDT resources for the VirtIO BAR0.
- NVMe PCI config now publishes its INTx line/pin fields consistently with the ACPI `_PRT` entry.
- Updated Android app version to `0.9.7-jitara-dev` (versionCode 16) and documented the default profile in the app UI.
- Validation: 37/37 Kotlin/JVM storage and adapter tests; DiskDepot Kotlin stub type-check; Rust lexical delimiter check 23/23; Guest platform wiring 17/17; Guest PCI/RAM/NVMe wiring 18/18; JNI ABI static check 7/7; VirtIO-Net wiring static check 15/15; AArch64 ELF static checks 3/3.
- Not validated: Rust compilation/Cargo tests (toolchain unavailable), Gradle APK build (Gradle/Android SDK/NDK unavailable), Android ARM64 runtime, Windows VirtIO driver loading, and host NAT/Internet connectivity.
- Limitation: default VirtIO backend is `OfflineVirtioNetBackend` and reports link-down. Device model is present but no user-mode NAT/DHCP/DNS/host socket bridge is implemented. GuestMachine CPU remains a bounded interpreter subset; Stage1D Native JIT is not integrated; Windows boot is not implemented.

## Dev 0.9.6

- Added the first integrated single-vCPU `GuestMachine` execution path: the bounded AArch64 Guest CPU fetches instructions through `Arm64Stage1Mmu` and routes translated data accesses through `GuestSystemBus`; the existing Stage1D Native JIT runner remains separate and is not yet retargeted to this machine context.
- Hardened ARM64 Stage-1 behavior: 4 KiB descriptor walking, EPD0/EPD1 translation faults, TLB invalidation, table-walk reads restricted to Guest RAM, MAIR Device mappings marked execute-never, unsupported EL0/EL1 big-endian modes rejected, and scalar alignment faults modeled when SCTLR_EL1.A is enabled.
- Fixed cross-page data access: each page segment is translated independently; stores translate every segment before committing bytes to avoid partial writes when a later page faults.
- Hardened EL0/EL1 exception entry/ERET with banked SP_EL0/SP_EL1, original faulting-PC ELR handling, PC-alignment syndrome, and correct IRQ/FIQ/SError vector-class preservation.
- Connected single-CPU GICv3 SPI/PPI delivery and Generic Timer PPI lines to the Guest CPU IRQ path; Guest ICC_IAR1_EL1 acknowledgement and ICC_EOIR1_EL1 EOI remain guest-visible operations.
- Added single-PE PSCI dispatch with SMC/HVC conduit selected consistently with FADT ARM_BOOT_ARCH.
- Expanded DSDT with a PCIe root bridge (`PNP0A08` / `_CBA` / `_CRS`) matching the software ECAM and NVMe BAR0 windows.
- Added UEFI-compatible `EFI_MEMORY_DESCRIPTOR` records for Conventional, ACPI Reclaim and MMIO regions plus an ACPI 2.0 Configuration Table entry descriptor. These are platform data structures, not EFI Boot Services or a firmware binary.
- Added machine configuration checks preventing the initial execution PC from overlapping the reserved ACPI table window.
- Added a static Guest platform source-wiring validator and dedicated regression tests for MMU, exceptions, GIC/timer, ACPI/UEFI map and machine integration.
- Updated Android version metadata to `0.9.6-jitara-dev` (versionCode 15).
- Validation scope and unavailable Rust/Android toolchain are documented in `docs/VALIDATION_REPORT_V0.9.6.md`.
- Boundary: this is still a bounded single-vCPU interpreter bring-up path. No complete A64 ISA/JIT machine execution, EDK2/EFI Boot Services, general PCIe, MSI/MSI-X/ITS, IOMMU, Windows device-driver stack or Windows boot is implemented.

## Dev 0.9.5

- Added fixed-size `GuestRam` with checked Guest Physical Address ranges and implemented `GuestPhysicalMemory` for NVMe DMA.
- Added one-bus `GuestPciRootComplex` with ECAM address decoding, BDF routing, absent-function reads, and fixed BAR0 assignment.
- Added `GuestSystemBus` to route physical accesses to RAM, ECAM and NVMe BAR0 MMIO; rejects RAM overlap with reserved regions.
- Reworked the app's NVMe diagnostic to share one `Arc<GuestRam>` between system bus and NVMe PRP DMA; probe now uses ECAM → PCI config → BAR0 → queues → PRP → same RAM → Native RAW.
- Added range validation for zero-length GuestRam reads/writes.
- Updated app display/version metadata to Dev 0.9.5.
- Added Guest PCI/Memory architecture notes and updated PCI/NVMe limitations.
- Source adds 14 GuestRam/GuestBus tests; subsystem source inventory is 66 Rust tests, not executed in this environment due to unavailable Cargo.

## Dev 0.9.4

- Added `native/src/pci_nvme.rs`: a bounded PCI Type-0 configuration-header and 64-bit non-prefetchable BAR0 software wrapper around the existing NVMe controller.
- Added PCI config-space reads/writes for the experimental vendor/device identity, NVMe mass-storage class code, BAR sizing/probing, Memory Space Enable and Bus Master Enable.
- Routed the in-app RAW diagnostic through PCI config → BAR0 → NVMe Admin/I/O queues → PRP → isolated Guest RAM → native RAW BlockDevice. This remains a local software-function test, not a real PCIe root complex or Guest-attached device.
- Added bus-master gating for queue doorbell writes and BAR bounds checks.
- Hardened PRP validation against overlapping/aliased payload segments before any data transfer.
- Reserved and unimplemented optional NVMe controller register reads now return zero in the supported 32-bit read path.
- Added 47 NVMe-controller and 5 PCI-wrapper Rust unit tests in source. Rust/Cargo is unavailable here, so these tests were not run.
- Updated Android version metadata to `0.9.4-jitara-dev` (versionCode 12).
- Host-side validation: 37 JVM storage tests; DiskDepot Kotlin stub type-check; Native ABI static consistency; 3 AArch64 ELF static checks. No Rust/Cargo build, Android APK build, or device execution.
- Boundary: no Guest PCI enumeration/root complex, real Guest DMA/Software MMU, Guest CPU submission, MSI/MSI-X/GIC delivery, Windows storage-driver integration, or Windows boot.

## Dev 0.9.3

- Added a transport-neutral NVMe software controller model in `native/src/nvme.rs`, connected to the Rust `BlockDevice` contract.
- Added bounded MMIO register behavior, Admin queues, one I/O queue pair, Identify, selected log/features, Create/Delete I/O Queues, READ/WRITE/FLUSH, PRP1/PRP2/one PRP-list page, completion phase, queue back-pressure, and shutdown state handling.
- Added `nativeProbeNvmeModel` and an app-side self-test for DiskDepot-managed RAW/IMG/BIN files. It performs a read-only LBA 0 through PRP into isolated `LinearGuestMemory` and compares the result with a direct RAW backend read.
- Tightened CQ IV validation for the no-transport-binding model, Number of Queues sequencing and reserved-value validation, VWC unsupported behavior, and pending-SQ deletion safety.
- Added tests for interrupt sink delivery, feature semantics, queue sequencing/deletion, FUA and the NVMe-to-RAW diagnostic path. Source contains 44 Rust unit tests; not executed because Cargo/Rust is unavailable.
- Bumped Android version metadata to `0.9.3-jitara-dev` (versionCode 11).
- Validation in this environment: 37 JVM storage tests; DiskDepot Kotlin stub type-check; Native ABI static consistency; 3 static AArch64 ELF checks. No Rust/Cargo build, Android APK build, or ARM64 device execution.
- Boundary: this is an isolated software-controller model, not a PCIe-attached Guest NVMe device. No real Guest RAM/MMU DMA, Guest CPU, GIC/MSI-X or Windows boot path is implemented.

## Dev 0.9.2

- Added a process-wide Rust `DeviceRegistry` for native RAW block handles, with monotonically allocated positive handles and per-device serialized I/O/close.
- Added JNI open/read/write/flush/close/error functions; native open duplicates the borrowed file descriptor with `F_DUPFD_CLOEXEC`.
- Added a 1 MiB maximum JNI transfer size; write-array length is checked before copying into Rust memory to avoid oversized temporary allocations. Preserved sector, range, access-mode and regular-file validation in the Rust backend.
- Added Kotlin `NativeRawBlockDevice`, a read-only adapter over the JNI backend that supports arbitrary byte-range reads by issuing bounded sector requests.
- DiskDepot can open a managed RAW/IMG/BIN image through the native adapter; MainActivity adds a first/last sector diagnostic action.
- Added Rust registry unit tests and Kotlin adapter behavior tests for unaligned reads, multi-call transfers, bounds, native errors and close semantics.
- Added `docs/NATIVE_BLOCK_ABI.md` and `tools/verify_native_block_abi.py`.
- Updated Android app version metadata to `0.9.2-jitara-dev` (versionCode 10).
- Validation: 37 JVM storage/adapter tests; DiskDepot Kotlin stub type-check; Native ABI static consistency check; three static AArch64 ELF checks. Rust/Cargo, Android APK and device execution were not performed.
- Boundary: this is a RAW native diagnostic/storage bridge only; there is still no Guest NVMe controller, Guest DMA/PRP mapping, or Windows boot path. QCOW2 remains a Kotlin read-only adapter and JournalOverlay remains an application-layer sidecar.

## Dev 0.9.1

- Hardened `JournalOverlay` lifecycle: synchronized, idempotent close; reads/writes/flush after close are rejected.
- Optimized extent overlap discovery in live writes and recovery to avoid duplicate scans.
- Added a deterministic 240-operation randomized last-writer-wins model test with repeated close/reopen recovery and byte-for-byte final comparison.
- Simplified QCOW2 reader close to one channel close.
- Updated Android app version metadata to `0.9.1-jitara-dev` (versionCode 9).
- Validation: 35 JVM storage tests, DiskDepot Kotlin stub type-check and three static AArch64 ELF checks pass. No APK, Rust/Cargo or device validation was performed.

## Dev 0.9.0

- Added unified Kotlin `VirtualBlockDevice` contract for RAW/QCOW2 read-only bases and JournalOverlay writable view.
- Replaced per-sector overlay map with extent indexing and coalesced reads.
- Added bounded QCOW2 L1/L2 metadata caches.
- Added DiskDepot block-device geometry and local COW read benchmarks.
- Added Rust RAW `BlockDevice` trait for the JNI probe; not connected to Guest NVMe.
