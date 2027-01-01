# JitaraVM Dev 0.9.9 — Validation Report

## Scope of this increment

Dev 0.9.9 connects DiskDepot's Kotlin `VirtualBlockDevice` interface to the default GuestMachine NVMe controller through a JNI `BlockDevice` adapter. The same interface can expose RAW/IMG/BIN, the supported read-only QCOW2 subset, and a mounted JournalOverlay virtual view. The default device profile remains NVMe system disk + modern VirtIO-Net PCI NIC + GPU disabled/deferred.

The native probe is a bounded integration diagnostic. It enumerates NVMe at PCI 00:01.0 and VirtIO-Net at 00:02.0, checks the default VirtIO link-down status, configures NVMe Admin queues, creates an I/O CQ/SQ, issues READ LBA0, and compares PRP-DMA bytes in the GuestMachine RAM with the DiskDepot `VirtualBlockDevice`. It is not a persistent VM session or a Windows boot test.

The NVMe Admin Create I/O CQ/SQ builders were corrected to match the controller's actual command-dword decoder:

- Create I/O CQ: CDW10 = QID/QSIZE (`0x0003_0001` for QID 1 and four entries); CDW11 = PC/IEN/IV (`0x0000_0003`, vector 0).
- Create I/O SQ: CDW10 = QID/QSIZE (`0x0003_0001`); CDW11 = CQID/PC (`0x0001_0001`); CDW12 = 0.

The probe validates the CID and status fields of both Admin completions and the I/O completion; it no longer treats the presence of an interrupt alone as command success.

## Checks executed and passed

| Check | Result | What it verifies |
|---|---:|---|
| `tools/verify_diskdepot_guest_nvme.py` | 15/15 PASS | DiskDepot → Kotlin interface → JNI → Rust BlockDevice → GuestMachine NVMe source wiring and COW action path |
| `tools/verify_native_block_abi.py` | 8 declarations/exports PASS | Kotlin NativeBridge declarations and Rust JNI export names |
| `tools/verify_default_hardware_profile.py` | 15/15 PASS | NVMe / VirtIO-Net / GPU-disabled defaults, offline link status, queue field layout checks, completion checks |
| `tools/verify_virtio_net.py` | 17 PASS | VirtIO-Net PCI identity, BAR/capabilities, RX/TX queues, DMA and GIC ISR wiring |
| `tools/verify_guest_platform_wiring.py` | 17/17 PASS | Guest CPU, MMU, exception, GIC/timer, PSCI, firmware and machine integration source wiring |
| `tools/verify_nvme_software_wiring.py` | 18 PASS | Guest RAM, ECAM, BAR routing and NVMe DMA source wiring |
| `tools/verify_rust_delimiters.py` | 24/24 PASS | Lexical delimiter balance across Rust source files; not a Rust parser/compiler |
| `scripts/verify_stage1d_samples.sh` | 3/3 PASS | Static ELF64 AArch64 sample/header/instruction checks; samples were not executed |
| `tools/qcow2-tests/run.sh` | 37/37 PASS | Kotlin/JVM RAW/QCOW2/JournalOverlay storage adapter and recovery tests |
| `tools/android-stubs/compile_diskdepot.sh` | PASS | Kotlin DiskDepot/QCOW2/VirtualBlockDevice/NativeBridge source type-check against minimal Android API stubs |

The two Kotlin checks were run separately after a combined validation command exceeded its overall execution window. Their independent runs completed successfully.

## Test inventory, not a pass count

The Rust source currently contains 252 `#[test]` declarations. They are source inventory only; none are counted as passed in this report.

## Not run / not verified

| Item | Status | Reason / boundary |
|---|---|---|
| `cargo test --manifest-path native/Cargo.toml` | NOT RUN | `cargo` and `rustc` are not installed in this environment |
| Rust JNI adapter compilation against `jni 0.21.1` | NOT VERIFIED | Requires Cargo/Rust toolchain |
| Android Gradle APK build | NOT RUN | Gradle and Android SDK/NDK are unavailable |
| Full `MainActivity.kt` Android compile | NOT RUN | The successful Kotlin stub check covers DiskDepot source files and NativeBridge, not the complete Android Activity/UI |
| Android ARM64 JNI runtime | NOT RUN | No Android device/runtime session is connected |
| Real GuestMachine persistent boot session | NOT IMPLEMENTED | The new code is an integration probe, not a long-running machine lifecycle |
| Windows 10/11 ARM64 boot | NOT IMPLEMENTED | Bounded CPU interpreter, no EDK2/EFI Boot Services/Windows boot hand-off |
| Host networking / Internet | NOT IMPLEMENTED | VirtIO-Net defaults to `OfflineVirtioNetBackend`, reports link-down and has no Android NAT/DHCP/DNS bridge |
| GPU | DELIBERATELY DEFERRED | `GraphicsControllerModel::Disabled` remains the default |

## Important implementation limits

- The JNI adapter uses a retained Java global reference during the native call, maps `readAt`/`writeAt`/`flush`, and leaves object close ownership with Kotlin's `use {}` scope. This lifetime path still needs an Android runtime stress test.
- QCOW2 support remains a restricted read-only subset. JournalOverlay is a Jitara private COW journal, not a QCOW2 writer; it can be opened through the same virtual block interface. The current GuestMachine probe validates LBA0 read/PRP DMA; it does not yet run a write/flush/recovery sequence through Guest NVMe.
- The NVMe controller remains a bounded model with one namespace and limited queue/command functionality. Correct queue field encoding in the probe is tested in source, but Rust execution cannot be confirmed until Cargo tests run.
- VirtIO-Net is a PCI device model with bounded split RX/TX queues. The default host backend is offline; the existence of the PCI function does not imply working network connectivity or a bundled Windows driver.
- GPU remains disabled. The Native JIT runner is not yet retargeted to the current GuestMachine context.

## Reproduction commands

```bash
python3 tools/verify_diskdepot_guest_nvme.py
python3 tools/verify_native_block_abi.py
python3 tools/verify_default_hardware_profile.py
python3 tools/verify_virtio_net.py
python3 tools/verify_guest_platform_wiring.py
python3 tools/verify_nvme_software_wiring.py
python3 tools/verify_rust_delimiters.py
bash scripts/verify_stage1d_samples.sh
bash tools/qcow2-tests/run.sh
bash tools/android-stubs/compile_diskdepot.sh
```
