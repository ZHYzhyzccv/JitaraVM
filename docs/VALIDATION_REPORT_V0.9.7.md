# JitaraVM Dev 0.9.7 validation report

## Scope of this build

Dev 0.9.7 fixes the default Guest hardware profile to:

- System disk: bounded NVMe PCI model (bus 0 / device 1 / function 0).
- Network: modern VirtIO-Net PCI model (bus 0 / device 2 / function 0, `1AF4:1041`).
- Graphics: disabled/deferred until the core VM engine is complete.

The VirtIO-Net model exposes modern PCI vendor capabilities, `VIRTIO_F_VERSION_1`, MAC/STATUS features, two split virtqueues (RX 0 / TX 1), bounded descriptor-chain processing, Guest DMA range checks, TX/RX handling, used-ring completion and a level-held GIC SPI. ACPI DSDT `_CRS` now includes the VirtIO BAR0 and `_PRT` maps NVMe/VirtIO INTA pins to their runtime GSI assignments.

**Network limitation:** the default backend is `OfflineVirtioNetBackend`, which reports link-down. There is no Android user-mode NAT, DHCP/DNS forwarding, host socket bridge or working Internet access. Windows Guest VirtIO driver installation is not bundled. The device model is present; network connectivity is not.

**GPU limitation:** `GraphicsControllerModel::Disabled` is the deliberate default. No virtual GPU or Windows GPU driver is implemented in this milestone.

## Executed validation

| Check | Result | Scope |
|---|---:|---|
| `bash tools/qcow2-tests/run.sh` | **37/37 passed** | Kotlin/JVM QCOW2 reader, RAW/QCOW2 adapters, JournalOverlay, DiskDepot block I/O and JNI adapter behavior using test stubs |
| `bash tools/android-stubs/compile_diskdepot.sh` | **Passed** | DiskDepot-related Kotlin sources type-check against minimal Android API stubs; not a full Android Gradle build |
| `python3 tools/verify_rust_delimiters.py` | **23/23 passed** | Lexical delimiter balance only; not Rust parsing or type-checking |
| `python3 tools/verify_guest_platform_wiring.py` | **17/17 passed** | Source-wiring consistency only |
| `python3 tools/verify_nvme_software_wiring.py` | **18/18 passed** | Source-wiring consistency only |
| `python3 tools/verify_native_block_abi.py` | **7/7 passed** | Kotlin declarations/Rust export name consistency only |
| `python3 tools/verify_virtio_net.py` | **16/16 passed** | VirtIO module, PCI, queues, DMA checks, interrupt, ACPI, default profile wiring consistency only |
| `bash scripts/verify_stage1d_samples.sh` | **3/3 passed** | ELF64/AArch64 static header and instruction checks; no AArch64 execution implied |
| Android XML/resource checks | **Passed** | Manifest/resources parse and app version/logo/resource consistency |
| Source archive integrity | **Passed** | ZIP test and SHA-256 generated after packaging |

## Rust tests present in source (not executed)

The native crate contains **245 `#[test]` declarations** at this snapshot. The newly relevant source tests include:

- VirtIO-Net PCI identity/capabilities, BAR sizing, VERSION_1 negotiation, queue overlap/alignment, offline backend, TX/RX loopback, rejection of unsupported header offload flags, and ISR-driven GIC line deassertion.
- GIC level-sensitive SPI re-pend/deassert behavior.
- NVMe PCI interrupt-line/pin fields matching the ACPI `_PRT` GSI.
- DSDT `_PRT` routing for NVMe and VirtIO endpoints.
- Default machine profile selecting NVMe + VirtIO-Net with GPU disabled.

These tests are **source inventory only**. `rustc` and `cargo` are unavailable in the current environment, so no Rust crate compile or Rust test execution is claimed.

## Not executed / not verified

- Rust/Cargo compile, `cargo test`, `cargo clippy`, `rustfmt`.
- Android Gradle APK build (Gradle, Android SDK/NDK unavailable).
- Android ARM64 device execution or JNI runtime.
- Windows ARM64 VirtIO driver loading or actual network connectivity.
- EDK2 build, UEFI Boot Services, Windows Boot Manager hand-off, or Windows 10/11 boot.
- Native JIT execution retargeted into `GuestMachine`; current GuestMachine CPU remains a bounded interpreter subset.

## Known engineering boundaries

- PCI model is a fixed single-bus ECAM/BAR software model; no general PCIe bridge tree/resource allocator/link training.
- VirtIO-Net uses a bounded split-ring-only model, no MSI-X/ITS, no multiqueue, no indirect descriptors, no checksum/GSO offload and no host network backend.
- NVMe remains a bounded single-device software controller model; NVMe interrupt notification is not a complete PCIe MSI-X/INTx implementation.
- Single-vCPU Guest machine; limited AArch64 ISA/MMU/exception subset.
- No full EDK2 firmware binary, EFI Boot Services, GOP, Windows driver stack or Windows boot.
