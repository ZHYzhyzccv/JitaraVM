# JitaraVM Dev 0.9.8 — Validation Report

## Scope

Dev 0.9.8 formalizes and regression-guards the default virtual hardware profile:

- System disk controller: bounded PCI NVMe model.
- Network device: modern VirtIO-Net PCI at bus 0/device 2/function 0 (`1AF4:1041`).
- Graphics: deliberately disabled/deferred (`GraphicsControllerModel::Disabled`).

A source audit found that `native/src/machine.rs` used `VirtioNetPciFunction` and `OfflineVirtioNetBackend` without importing those names. The missing import was fixed. `tools/verify_virtio_net.py` now explicitly checks that the machine constructor imports and constructs the concrete VirtIO device using the offline backend. `tools/verify_default_hardware_profile.py` adds a broader regression guard for the profile, PCI identity, ACPI routing, UI and version metadata.

## Executed checks

| Command / check | Result | What it proves |
|---|---:|---|
| `bash tools/qcow2-tests/run.sh` | **37/37 passed** | Kotlin/JVM QCOW2 reader, RAW/QCOW2 adapters, JournalOverlay recovery, native RAW adapter behavior and local storage diagnostics using the project's test harness |
| `bash tools/android-stubs/compile_diskdepot.sh` | **Passed** | DiskDepot Kotlin sources type-check against minimal Android API stubs; not a complete Android/Gradle build |
| `python3 tools/verify_rust_delimiters.py` | **23/23 passed** | Lexical delimiter balance in all Rust source files; not Rust parsing/type-checking |
| `python3 tools/verify_guest_platform_wiring.py` | **17/17 passed** | Static source-wiring checks for Guest CPU/MMU/bus/exception/GIC/timer/PSCI/firmware integration |
| `python3 tools/verify_nvme_software_wiring.py` | **18/18 passed** | Static source-wiring checks for Guest RAM, ECAM, BAR0, NVMe queue and PRP integration |
| `python3 tools/verify_native_block_abi.py` | **7 Kotlin declarations / Rust exports matched** | JNI name/signature source consistency only |
| `python3 tools/verify_virtio_net.py` | **17/17 passed** | VirtIO-Net model, PCI routing, machine import/backend, queues, DMA, interrupt and ACPI source consistency |
| `python3 tools/verify_default_hardware_profile.py` | **11/11 passed** | NVMe + VirtIO-Net + GPU-disabled defaults, offline network disclosure, device routing and version contract |
| `bash scripts/verify_stage1d_samples.sh` | **3/3 passed** | Static ELF64/AArch64 file header and instruction checks; no ARM64 execution implied |
| Android XML parsing | **4/4 passed** | XML well-formedness for the current app resources |
| Version / brand / documentation resources | **9/9 passed** | Dev 0.9.8/versionCode 17, official user-provided logo assets and documented hardware profile consistency |

## Rust tests present in source (not executed)

The native crate contains **245 `#[test]` declarations** at this snapshot. They include VirtIO PCI identity/capability negotiation, queue bounds, descriptor DMA, TX/RX behavior, ISR deassertion, GIC level-sensitive interrupt handling, GuestMachine default profile, PCI/NVMe integration, Guest MMU, exception entry/return, timer, PSCI and ACPI/EFI platform tests.

This number is a source inventory only. `rustc`, `cargo` and `rustfmt` are unavailable in the current environment. No Rust compile, `cargo test`, `cargo clippy` or Rust formatting check is claimed.

## Not executed / not verified

- Rust crate compilation and unit-test execution.
- Android Gradle APK build (Gradle, Android SDK and NDK are unavailable).
- Android ARM64 installation, JNI runtime or real-device execution.
- Windows ARM64 VirtIO driver loading or actual network connectivity.
- Android user-mode NAT, DHCP/DNS, host socket bridge or Internet access.
- EDK2 firmware build, EFI Boot Services, Windows Boot Manager hand-off, or Windows 10/11 ARM64 boot.
- GPU operation (deliberately deferred).

## Runtime and compatibility boundaries

- NVMe is the default system-disk controller **model**. The present device implementation is bounded; this does not mean every DiskDepot format is connected to the Rust `BlockDevice` or is bootable by Windows. Kotlin QCOW2 and JournalOverlay are not yet integrated as writable Guest NVMe backends.
- VirtIO-Net is the default network PCI **device model**, not a working Internet connection. `OfflineVirtioNetBackend` reports link-down, accepts/drops TX frames and returns no RX packets. No NAT, DHCP/DNS forwarding, host socket bridge or packaged Windows ARM64 driver is included.
- GPU remains disabled until the core VM is complete.
- GuestMachine CPU uses a bounded interpreter subset through the Stage-1 MMU and GuestSystemBus. The Stage1D Native JIT runner is **not** retargeted to GuestMachine.
- Guest machine is single-vCPU and uses bounded PCI/ECAM/BAR/GIC/NVMe/VirtIO implementations. It is not a complete PCIe transport or complete ARMv8 platform.
- ACPI tables and EFI memory descriptor data exist, but no runnable EDK2 firmware, EFI System Table/Boot Services or Windows boot hand-off exists.
- JitaraVM remains pre-alpha and cannot boot Windows 10/11 ARM64 in this version.
