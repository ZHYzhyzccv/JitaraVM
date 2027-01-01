<div align="center">

<img src="assets/brand/jitaravm-logo.png" alt="JitaraVM logo" width="160" />

# JitaraVM

**Android ARM64 Native JIT Virtual Machine — research project**

[![Status](https://img.shields.io/badge/status-pre--alpha-orange)](#project-status)
[![Platform](https://img.shields.io/badge/platform-Android%20ARM64-3DDC84)](#requirements)
[![Execution](https://img.shields.io/badge/DBT-ARM64%20%E2%86%92%20ARM64-2563EB)](#architecture)

</div>

JitaraVM is an experimental Android ARM64 full-system software-virtual-machine project. Its long-term goal is to run Windows 10 ARM64 and Windows 11 ARM64 locally on ordinary ARM64 Android devices using a custom **ARM64-to-ARM64 native dynamic binary translation (DBT/JIT) engine**, software-managed guest privileged state, UEFI/ACPI firmware, and virtual devices.

The project is designed without requiring root access and without using KVM, Android Hypervisor, QEMU TCG, a cloud PC, or remote execution.

> **Important: JitaraVM is pre-alpha development software. The current source does not boot Windows.** The current native engine is a Stage1D-derived instruction-subset test harness, not a complete ARM64 system emulator.

## 中文说明

中文项目介绍请见 [`README_ZH.md`](README_ZH.md)。JitaraVM 当前处于 Pre-alpha 阶段：源码尚不能启动 Windows 10/11 ARM64；现有 JIT、DiskDepot 和磁盘格式检查功能均按实际实现范围标注。

## Official logo

The chip-and-orbit mark supplied for the project is the official JitaraVM logo. The same artwork is used by the Android launcher icon, in-app brand header, and the square group/avatar assets under `assets/brand/`. Please keep the mark and its proportions unchanged when producing additional sizes.

## Project status

### Present in the source tree

- Android application shell with a restrained gray-and-white UI, pill-shaped controls, and a technical app icon.
- Existing Stage1D Kotlin/Rust JNI integration and AArch64 native-code-cache permission probe.
- A limited ARM64 instruction decoder/lowering path, selected AdvSIMD/FP instructions, static/dynamic branch-link tests, and an ELF test runner.
- Software SMC invalidation tests (software-checked; not host `SIGSEGV` write protection).
- **DiskDepot**, the app-internal virtual-disk repository: SAF import, staged commit, SHA-256, manifest recovery, duplicate detection, integrity verification, cancellable import, and export backup with a second SHA-256 check.
- Bounded file-signature inspection for QCOW1/QCOW2, VHDX, VMDK, QED, VDI, plus seekable VHD footer and DMG UDIF trailer probes.
- A native RAW regular-file block backend using duplicated descriptors and positioned `pread`/`pwrite`, 512/4096-byte logical sectors, bounds/alignment checks, explicit data flush, and a read-only JNI probe.
- A bounded software Guest physical bus: one-bus ECAM/BDF routing, fixed BAR0 MMIO for NVMe and modern VirtIO-Net, fixed `GuestRam`, and a shared RAM allocation used by the bus and NVMe/VirtIO DMA.
- **Default virtual hardware profile:** NVMe for the system disk, modern VirtIO-Net PCI for networking, and GPU disabled/deferred until the CPU/MMU/firmware/device core is complete. VirtIO-Net is exposed as PCI device 00:02.0 (1AF4:1041) with modern common/notify/ISR/device capabilities, feature negotiation, RX/TX split queues and a bounded descriptor engine. The default backend is intentionally offline/link-down; Android NAT/host networking and Windows guest driver installation are not implemented yet.
- A unified Kotlin `VirtualBlockDevice` interface used by read-only RAW/QCOW2 adapters and the writable Jitara journal overlay. It exposes capacity, sector geometry, byte/sector I/O, writable capability, and explicit flush.
- An extent-indexed journal overlay with last-writer-wins range splitting and coalesced reads, avoiding a boxed map entry and separate file read for every sector.
- Bounded QCOW2 metadata caches: an L1 table cache for small active tables and a 16 MiB byte-budgeted L2 LRU cache.
- DiskDepot diagnostics for first/last logical-sector reads and COW virtual-view read benchmarking. These measure the Kotlin local adapter path, not Guest NVMe.
- A configurable page-map test helper for 4 KiB, 16 KiB, and 64 KiB granularities. This helper is not a complete ARMv8 page-table implementation.

### Not implemented yet

- Complete ARMv8 A64 instruction coverage or a production-ready optimizing/tiered JIT.
- Full guest EL1 system-register semantics, exception levels, interrupt routing, or multi-vCPU memory consistency.
- A complete ARMv8 stage-1 software MMU, guest TLB, ASID management, and cross-core TLB shootdown.
- Host page-protection + `SIGSEGV`-based hardware-like SMC handling.
- EDK2 integration as a runnable platform, EFI Boot Services, GOP and Windows boot hand-off. The current ACPI/ECAM/GuestRam/NVMe/VirtIO-Net path is a bounded software machine-bus prototype, not yet a Windows-attached device.
- VirtIO-Net host connectivity: the default PCI device currently uses an explicit offline backend (link-down). There is no Android user-mode NAT, DHCP/DNS forwarding, socket bridge, or tested Windows VirtIO driver installation. Its split queues and bounded PCI transport are a device-model prototype, not a working Internet connection.
- Complete QCOW2/VHD/VHDX/VDI/VMDK/QED block adapters. RAW works through the Native block backend and bounded PCI/ECAM/NVMe software diagnostic. The Kotlin QCOW2 subset and JournalOverlay are not yet connected to the Rust Native BlockDevice/NVMe path. Current format inspection is not full format support.
- Windows Boot Manager integration, Windows kernel boot, Windows drivers, or a working Windows desktop.
- A complete Windows GPU acceleration path.

## Architecture direction

```text
Windows 10 / Windows 11 ARM64 (planned guest)
                 │
                 ▼
        Jitara Turbo Engine (planned)
        ARM64 → ARM64 Native DBT/JIT
                 │
                 ▼
      Software-managed Guest CPU/MMU
                 │
                 ▼
     UEFI / ACPI / virtual device platform
                 │
                 ▼
       Android ARM64 application process
       NDK · Rust JNI · native memory · Vulkan
```

The words **native JIT** refer to the intended guest-instruction execution path: supported guest AArch64 instructions are lowered into host AArch64 machine code. Guest EL1 and virtual hardware still need to be implemented in software; the Android application does not acquire host EL1 privileges.

## DiskDepot

DiskDepot is an internal JitaraVM feature, not a separate product. It keeps managed virtual-disk copies in app-private storage and provides a safer alternative to repeatedly accessing a SAF/cloud document provider at VM runtime.

- **External reference:** keep a SAF URI and access the source document through Android's document provider.
- **Managed copy:** copy the image into `filesDir/disk_depot`, hash it during import, write a manifest, and commit from a staging directory.
- **Backup:** export a managed image through Android's document picker and verify the copied content against the manifest SHA-256.
- **Recovery:** rebuild repository records from committed manifests and remove old abandoned staging transactions.

Copying an image into DiskDepot can reduce document-provider or remote-storage overhead. It does not guarantee a speedup over an already-local file that is accessed efficiently through a native file descriptor.

The app-private repository is removed if the app is uninstalled. Export important images before uninstalling or clearing app data.

## Virtual disk format roadmap

The long-term goal is broad compatibility with virtual-disk formats and block features without using QEMU as a runtime dependency. Dev 0.9.9 adds a separate JNI adapter over Kotlin `VirtualBlockDevice`, allowing the restricted QCOW2 reader and JournalOverlay virtual view to be passed into the default GuestMachine NVMe controller alongside RAW/IMG/BIN. The older `NativeRawBlockDevice` handle API remains RAW-file-specific. QCOW2 is still a limited read-only subset, JournalOverlay is a private COW journal, and most other formats remain catalogue/signature-only.

See [`docs/DISK_FORMAT_MATRIX.md`](docs/DISK_FORMAT_MATRIX.md) for precise support. Current QCOW2 limits include no backing chain, external data file, compression, encryption, extended L2 entries or snapshot selection. The private JournalOverlay is an application-layer COW log, not a standard QCOW2 writer.


## NVMe specification reference

The NVM Express specification pages currently list Base Specification 2.4, NVM Command Set 1.3, and NVMe over PCIe Transport 1.4. JitaraVM implements only a bounded subset and does not claim full NVMe conformance. See the [official Base Specification page](https://nvmexpress.org/specification/nvm-express-base-specification/), [NVM Command Set page](https://nvmexpress.org/specification/nvm-command-set-specification/), and [NVMe over PCIe Transport page](https://nvmexpress.org/specification/nvme-over-pcie-transport-specification/).

## Requirements

- Android Studio with JDK 17
- Android SDK Platform 36 and Build Tools 36
- Android NDK (side-by-side)
- Rust stable 1.77 or newer
- `cargo-ndk`
- Gradle 8.13
- Android ARM64 device for native machine-code execution tests

This project currently builds only the `arm64-v8a` ABI. Host-side Kotlin stub tests do not replace an Android SDK/NDK build or a physical-device test.

## Dev 0.9.2 native RAW/JNI bridge

- Unified Kotlin `VirtualBlockDevice` contract for RAW/QCOW2 read-only base adapters and writable JournalOverlay views, including sector geometry, bounds checks, sector helpers, and explicit flush.
- JournalOverlay uses an extent index with last-writer-wins range splitting and coalesced reads, reducing per-sector index and I/O overhead.
- QCOW2 active L1 metadata cache for small tables and a 16 MiB byte-budgeted L2 LRU cache.
- DiskDepot diagnostics inspect first/last logical sectors through the common interface and benchmark the COW virtual view.
- Rust `DeviceRegistry` owns duplicated RAW file descriptors behind stable handles; JNI exposes open/read/write/flush/close and per-thread error reporting. JNI write-array length is checked before copying into Rust memory, enforcing the 1 MiB bound before temporary allocation.
- Kotlin `NativeRawBlockDevice` implements the shared `VirtualBlockDevice` contract, opens managed base images read-only, and splits arbitrary reads into aligned requests no larger than 1 MiB.
- DiskDepot adds a managed RAW native-backend diagnostic action. This bridge remains diagnostic-only and is not attached to Guest NVMe.
- The bundled `examples/disk_reader_demo.qcow2` remains a tiny, explicitly non-bootable diagnostic fixture.
- JournalOverlay close is now idempotent; all read/write/flush access after close is explicitly rejected.
- Extent overlap discovery avoids a duplicate range scan in both live writes and journal recovery.
- Added a deterministic 240-operation randomized last-writer-wins model test with repeated close/reopen recovery and byte-for-byte comparison.
- Removed a duplicate close call in the QCOW2 reader.
- JVM storage/adapter tests: 37 passed; DiskDepot Kotlin type-check and Native ABI static consistency check passed. Android APK, Rust/Cargo and device execution were not performed.
- See [`docs/VALIDATION_REPORT_V0.9.2.md`](docs/VALIDATION_REPORT_V0.9.2.md), [`docs/NATIVE_BLOCK_ABI.md`](docs/NATIVE_BLOCK_ABI.md), [`docs/VIRTUAL_BLOCK_DEVICE.md`](docs/VIRTUAL_BLOCK_DEVICE.md), [`docs/QCOW2_READ_ONLY.md`](docs/QCOW2_READ_ONLY.md), [`docs/JOURNAL_OVERLAY.md`](docs/JOURNAL_OVERLAY.md), and [`docs/DISK_IO_BENCHMARK.md`](docs/DISK_IO_BENCHMARK.md).

## Dev 0.9.3 NVMe software-controller model

- Added a transport-neutral NVMe controller model in `native/src/nvme.rs`, connected to the existing Rust `BlockDevice` trait.
- Implements bounded MMIO register behavior, Admin SQ/CQ processing, one I/O queue pair, Identify Controller/Namespace/Active Namespace List, selected Get Log Page baselines, selected Set/Get Features, Create/Delete I/O Queue, READ/WRITE/FLUSH, completion phase, queue-full back-pressure, and normal/abrupt shutdown state handling.
- Implements PRP1, PRP2 and one PRP-list page, validates all DMA segments before transfer, rejects SGL/fused commands and unsupported command fields, and caps each data transfer at 1 MiB.
- READ/WRITE accept LR/FUA within the implemented field subset; READ DSM hints are accepted as hints and ignored. FUA flushes the backend at the defined point. VWC is reported absent and its optional feature is rejected.
- The Create I/O Completion Queue IV field is required to be zero because this model has no transport binding. Interrupt-enabled CQ creation is accepted only with a registered vector-zero sink; polling mode is used by the app diagnostic.
- Number of Queues is initialized before I/O queue creation; later Set Features requests return Command Sequence Error. The controller allocates one I/O SQ/CQ pair and reports the zero-based allocation.
- Added `nativeProbeNvmeModel`: the app opens a managed RAW image read-only, runs Identify and queue setup in isolated 2 MiB `LinearGuestMemory`, performs NVMe READ LBA 0 through PRP into that test RAM, and byte-compares the data with the RAW backend. It does not modify the source disk.
- At Dev 0.9.3 there was no PCI configuration/BAR wrapper. Dev 0.9.4 adds a local software Type-0 config header and 64-bit BAR0 wrapper, but still has no Guest PCI root complex, Guest config routing, real Guest RAM/MMU DMA, Guest CPU command submission or GIC/MSI-X transport. Multiple namespaces/queues, SGL, chained PRP-list pages and full NVMe conformance are also absent.
- Dev 0.9.3 contained 44 NVMe Rust tests; Dev 0.9.4 adds three NVMe tests (PRP payload-alias rejection, reserved-register reads, and unaligned MMIO-read validation) plus five PCI-wrapper tests. The current source therefore contains 47 NVMe and 5 PCI tests (52 total); none were executed here because Rust/Cargo is unavailable.
- Current official NVM Express specifications list Base 2.4 and NVM Command Set 1.3; this implementation remains a limited NVMe 2.0-style prototype and does not claim compliance with the complete current specifications. See [`docs/NVME_CONTROLLER_MODEL.md`](docs/NVME_CONTROLLER_MODEL.md).

## Dev 0.9.4 PCI function and BAR0 software wrapper

- Added `native/src/pci_nvme.rs`: a small PCI Type-0 configuration function model with experimental `1D1D:0001` identity, NVMe mass-storage class code, a 64-bit non-prefetchable 8 KiB BAR0, BAR sizing reads, Memory Space Enable and Bus Master Enable.
- The in-app RAW diagnostic now assigns BAR0 and routes controller setup/doorbells through the PCI config/BAR wrapper before reaching the NVMe controller and PRP data path.
- Bus Master Enable is required for queue-doorbell writes because those writes trigger controller DMA to queue/data memory. BAR accesses are range-checked and reserved optional controller register reads return zero.
- PRP validation now rejects both PRP-list/payload overlap and overlapping/aliased payload segments before any data transfer.
- The app diagnostic remains isolated: `LinearGuestMemory` is not Jitara's real Guest RAM/MMU, and the software PCI function is not enumerated by a Guest PCI root complex. This is not a Windows-visible PCIe NVMe device.
- Source contains 47 NVMe controller tests and 5 PCI-wrapper tests; none were run because Rust/Cargo is unavailable. See [`docs/PCI_NVME_FUNCTION.md`](docs/PCI_NVME_FUNCTION.md) and [`docs/VALIDATION_REPORT_V0.9.4.md`](docs/VALIDATION_REPORT_V0.9.4.md).


## Dev 0.9.5 Guest PCI / shared Guest RAM / NVMe DMA integration

- Added fixed Guest RAM (`GuestRam`) with bounded GPA checks and the `GuestPhysicalMemory` interface used by the NVMe controller.
- Added a one-bus software PCI root/ECAM router (`GuestPciRootComplex`) and a unified physical address router (`GuestSystemBus`) for RAM, ECAM and the fixed NVMe BAR0 window.
- The NVMe controller and GuestSystemBus share the same `Arc<GuestRam>`. PRP DMA must resolve wholly into RAM and cannot target ECAM or BAR MMIO holes.
- The app's read-only diagnostic now performs ECAM enumeration/configuration, MSE/BME enable, BAR0 controller setup, Admin/I/O queue setup, READ LBA 0 via PRP into the shared Guest RAM, then byte-compares against Native RAW.
- Exact boundaries: one PCI bus, one NVMe function, fixed ECAM/BAR addresses and 2 MiB probe RAM. No Guest CPU execution through this bus, no complete ARM64 Stage-1 page-table walker, no IOMMU, no PCIe transport/bridge allocator, no MSI-X/GIC path, no UEFI/ACPI Windows boot.
- There are 66 Rust tests in the PCI/RAM/NVMe subsystem source and 152 `#[test]` functions across the native crate; Rust/Cargo tests were not executed because the toolchain is unavailable in this build environment. See [`docs/GUEST_PCI_MEMORY.md`](docs/GUEST_PCI_MEMORY.md) and [`docs/VALIDATION_REPORT_V0.9.5.md`](docs/VALIDATION_REPORT_V0.9.5.md).

## Host-side validation

Run the host checks separately from the repository root:

```bash
./tools/qcow2-tests/run.sh
./tools/android-stubs/compile_diskdepot.sh
./scripts/verify_stage1d_samples.sh
python3 ./tools/verify_native_block_abi.py
python3 ./tools/verify_nvme_software_wiring.py
python3 ./tools/verify_guest_platform_wiring.py
python3 ./tools/verify_virtio_net.py
python3 ./tools/verify_default_hardware_profile.py
```

These checks cover JVM storage tests, Kotlin type-checking against minimal Android API stubs, static JNI symbol/wiring checks, and static metadata checks for packaged AArch64 ELF samples. They do not build the APK, compile Rust, execute AArch64 machine code, emulate a real PCIe bus, or boot Windows.

## Build

Read [`docs/BUILD_ANDROID.md`](docs/BUILD_ANDROID.md). In summary:

```bash
# Build Rust/JNI library (Android NDK + cargo-ndk required)
./scripts/build_native.sh

# Then build the APK using Gradle 8.13 / Android Studio
./gradlew assembleDebug
```

The supplied `gradlew` scripts are delegation scripts; this repository does not include the official Gradle wrapper JAR. A local Gradle 8.13 installation is required.

## Development and validation
- [`docs/CHANGELOG.md`](docs/CHANGELOG.md) — release history

- [`docs/JITARA_ROADMAP.md`](docs/JITARA_ROADMAP.md) — technical roadmap
- [`docs/DISKDEPOT.md`](docs/DISKDEPOT.md) — DiskDepot behavior and safety
- [`docs/DISK_FORMAT_MATRIX.md`](docs/DISK_FORMAT_MATRIX.md) — catalogue vs parser/backend status
- [`docs/VALIDATION_REPORT_V0.9.9.md`](docs/VALIDATION_REPORT_V0.9.9.md) — current checks performed, timeouts, source test inventory and outstanding validation
- [`docs/GUEST_PCI_MEMORY.md`](docs/GUEST_PCI_MEMORY.md) — ECAM, Guest RAM, physical bus and NVMe PRP DMA integration
- [`docs/NVME_CONTROLLER_MODEL.md`](docs/NVME_CONTROLLER_MODEL.md) — supported NVMe software-model subset and transport boundary
- [`docs/PCI_NVME_FUNCTION.md`](docs/PCI_NVME_FUNCTION.md) — software PCI function/BAR0 wrapper and its limits
- [`docs/NATIVE_BLOCK_ABI.md`](docs/NATIVE_BLOCK_ABI.md) — Rust/Kotlin RAW block-device JNI bridge
- [`docs/JOURNAL_OVERLAY.md`](docs/JOURNAL_OVERLAY.md) — experimental append-only COW layer
- [`docs/QCOW2_READ_ONLY.md`](docs/QCOW2_READ_ONLY.md) — real supported QCOW2 read subset
- [`docs/DISK_IO_BENCHMARK.md`](docs/DISK_IO_BENCHMARK.md) — local storage diagnostic scope
- [`docs/RAW_BLOCK_BACKEND.md`](docs/RAW_BLOCK_BACKEND.md) — initial RAW block backend contract
- [`docs/VIRTUAL_BLOCK_DEVICE.md`](docs/VIRTUAL_BLOCK_DEVICE.md) — unified block-device adapter contract
- [`docs/BRANDING.md`](docs/BRANDING.md) — official logo assets and usage
- [`docs/OPEN_SOURCE_RELEASE_CHECKLIST.md`](docs/OPEN_SOURCE_RELEASE_CHECKLIST.md) — GitHub publication checklist
- [`docs/LIMITATIONS.md`](docs/LIMITATIONS.md) — known limitations

Contributions should include reproducible test cases and must not describe a file-signature probe as a full disk parser, a JIT permission probe as successful JIT execution, or a guest ELF test as Windows boot support.

## Upstream research

The project studies public architecture and implementation ideas from same-ISA dynamic binary translation and software-virtual-machine projects, including Henge and WindowsiOS. Their source code is not automatically included in this repository. Any future code reuse must be reviewed file-by-file for license compatibility, attribution, and corresponding-source obligations.

## License

No project-wide license has been selected in this development snapshot. Before publishing source for reuse, choose and add a license that is compatible with every included source file and dependency. Do not assume that the repository is permissively licensed until a `LICENSE` file is added.


## Dev 0.9.6 — Guest CPU / MMU / Exceptions / GIC Timer / ACPI Integration

Dev 0.9.6 adds a bounded single-vCPU software-machine execution path. The Guest CPU fetches instructions through the ARM64 Stage-1 MMU and GuestSystemBus; translated data accesses are routed through the same physical bus. Cross-4-KiB-page scalar accesses are translated segment by segment, and stores pre-translate all segments before committing bytes. The MMU adds MAIR Device execute-never handling and rejects unsupported big-endian modes. The exception model preserves EL0/EL1 stack banks and distinct synchronous/IRQ/FIQ/SError vectors. A single-CPU GICv3 PPI/SPI model and Generic Timer PPIs are connected to the CPU path. PSCI SMC/HVC selection matches FADT. DSDT now exposes a PCIe root bridge matching ECAM/BAR0, and the platform can serialize EFI memory descriptor records.

This remains **pre-alpha**. The machine CPU is a bounded interpreter subset; the Stage1D Native JIT runner is not yet retargeted to this machine context. The GIC is single-CPU and does not implement ITS/MSI-X; ACPI tables and EFI descriptor data are generated, but no EDK2 firmware, EFI Boot Services, GOP/Block I/O protocols or Windows boot hand-off is present. Complete Windows 10/11 ARM64 boot is not implemented. See [`docs/GUEST_PLATFORM_INTEGRATION.md`](docs/GUEST_PLATFORM_INTEGRATION.md) and [`docs/VALIDATION_REPORT_V0.9.6.md`](docs/VALIDATION_REPORT_V0.9.6.md).


## Dev 0.9.7 — Default NVMe + VirtIO-Net hardware profile

- The default `MachineConfig` now explicitly selects NVMe for the system disk, modern VirtIO-Net PCI for networking, and `GraphicsControllerModel::Disabled` (GPU work is deferred until the core VM is complete).
- Added the bounded modern VirtIO-Net PCI function at bus 0 / device 2 / function 0 (`1AF4:1041`), with common/notify/ISR/device vendor capabilities, `VIRTIO_F_VERSION_1`, MAC/status features, two split virtqueues (RX queue 0, TX queue 1), descriptor/ring/Guest DMA range validation, TX/RX processing and used-ring completion.
- Added a GIC level-sensitive SPI line for VirtIO PCI INTx; reading the ISR deasserts the line. ACPI DSDT now advertises both NVMe and VirtIO BAR windows and `_PRT` routes the endpoint INTA pins to the runtime GSI assignments.
- The default network backend is deliberately `OfflineVirtioNetBackend`: the PCI NIC is enumerable by the software model but reports link-down, drops outbound frames and has no Android NAT/Internet backend yet. Windows ARM64 VirtIO driver installation is also not included.
- Validation: 37/37 Kotlin/JVM storage and block-adapter tests; DiskDepot Kotlin type-check against minimal Android stubs; Rust lexical delimiter check 23/23; Guest platform wiring 17/17; Guest PCI/RAM/NVMe wiring 18/18; Native JNI ABI static check 7/7; VirtIO-Net wiring static check 15/15; AArch64 ELF static checks 3/3. Rust/Cargo unit tests, Rust compile, Android Gradle APK build and Android device/Windows driver/network tests were not run.
- Boundary: this is a default device-model configuration, not yet a working Windows VM. The GuestMachine CPU remains a bounded interpreter subset; the Stage1D Native JIT is not retargeted; no EDK2 EFI Boot Services or Windows boot hand-off exists.


## Dev 0.9.8 — Default virtual hardware contract

- Default system-disk controller: NVMe PCI model. This is the default device profile, not a claim that arbitrary DiskDepot formats can already boot Windows.
- Default network device: modern VirtIO-Net PCI at bus 0/device 2/function 0 (`1AF4:1041`) with bounded split RX/TX queues, Guest DMA validation and level-held INTx model.
- GPU is intentionally disabled/deferred (`GraphicsControllerModel::Disabled`) until the core CPU/MMU/firmware/device implementation is complete.
- Network limitation: `OfflineVirtioNetBackend` reports link-down. No Android NAT, DHCP/DNS, host socket bridge, Internet connectivity or packaged Windows ARM64 VirtIO driver is available. VirtIO-Net is the default device model, not a working network connection.
- Fixed a missing VirtIO constructor/backend import in `GuestMachine` and strengthened static checks to guard the integration.
- See [`docs/VIRTUAL_HARDWARE_PROFILE.md`](docs/VIRTUAL_HARDWARE_PROFILE.md) and [`docs/VALIDATION_REPORT_V0.9.8.md`](docs/VALIDATION_REPORT_V0.9.8.md).


## Dev 0.9.9 — DiskDepot → JNI → Guest NVMe; default VirtIO-Net

Dev 0.9.9 adds a JNI adapter that wraps the Kotlin `VirtualBlockDevice` contract as the Rust `BlockDevice` passed into the default `GuestMachine`. RAW/IMG/BIN and the restricted read-only QCOW2 adapter can use the same NVMe path. A JournalOverlay view can also be attached through its own COW-card diagnostic action, where `writeAt` and `flush` remain backed by the journal rather than modifying the base image. The probe enumerates NVMe PCI 00:01.0 and modern VirtIO-Net PCI 00:02.0, creates NVMe Admin/I/O queues and verifies a READ of LBA0 by comparing the PRP-DMA bytes in Guest RAM with the DiskDepot backend.

The default hardware contract remains **NVMe system disk + VirtIO-Net network device + GPU disabled/deferred**. The current VirtIO backend is deliberately offline/link-down; no Android NAT/DHCP/DNS/Internet or packaged Windows VirtIO driver is included. The new probe is a real device-model/storage data-path diagnostic, not a persistent VM boot session and not proof of Windows bootability. Guest CPU remains a bounded interpreter, the Stage1D Native JIT is not retargeted, and EDK2/EFI Boot Services and Windows boot hand-off remain unimplemented. See [`docs/VIRTUAL_HARDWARE_PROFILE.md`](docs/VIRTUAL_HARDWARE_PROFILE.md), [`docs/DISKDEPOT.md`](docs/DISKDEPOT.md), and [`docs/VALIDATION_REPORT_V0.9.9.md`](docs/VALIDATION_REPORT_V0.9.9.md).
