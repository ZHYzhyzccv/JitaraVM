# JitaraVM Dev 0.7.0 — Validation report

## Changes in this increment

- Replaced the previous placeholder app mark with the logo supplied by the user. The source upload is retained unchanged under `assets/brand/jitaravm-logo-source.png`; square app/README/avatar derivatives are generated from the centered artwork panel.
- Updated launcher icon density assets and the in-app header drawable to use the official mark.
- Added `native/src/block_device.rs`: duplicated-FD RAW regular-file backend using positioned `pread`/`pwrite`, 512/4096-byte logical sectors, geometry reporting, range and alignment checks, read-only protection, and explicit `fdatasync`.
- Added a read-only JNI probe and a UI action for the currently selected RAW/IMG/BIN image.
- Added Rust unit tests for I/O round-trip, cursor independence, bounds, alignment, read-only operation, sector geometry, and unsupported capacity/sector-size combinations.
- Updated version metadata to Dev 0.7.0 and added storage-backend and branding documentation.

## Checks performed

- Logo crop and export dimensions checked: supplied source is 987 × 765 RGBA; square artwork panel crop is 690 × 690; launcher and group-avatar derivatives were generated.
- Launcher resources and adaptive-icon XML inspected.
- JNI method name/signature matched against `NativeBridge.kt` and `MainActivity.kt` call site.
- Source inspection confirms RAW probe opens selected file read-only, duplicates the descriptor natively, and reads only the first logical sector.
- Project docs explicitly distinguish the new RAW file backend from a Guest NVMe attachment and from Windows boot support.

## Not run / not verified

- Rust `cargo test`, `cargo check`, and Android NDK native build: not run; Rust/Cargo are unavailable in the current environment.
- Gradle sync and APK build: not run; Gradle and Android SDK/NDK are unavailable.
- Android ARM64 device execution of RAW JNI probe: not run.
- Full Android UI visual validation: not run.
- RAW block backend is not yet connected to a Guest NVMe controller.
- QCOW2/VHD/VHDX/VDI/VMDK parsing and writable block adapters are not implemented by this increment.
- Full Guest EL1/MMU/interrupts/UEFI/ACPI/device models and Windows 10/11 ARM64 boot remain unimplemented.

## Interpretation

Dev 0.7.0 contains a real source implementation of a RAW positioned-I/O file backend and additional tests, but no executed Rust or Android build is claimed. The app remains a pre-alpha development workbench and does not boot Windows.
