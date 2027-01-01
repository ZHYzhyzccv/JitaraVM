# JitaraVM Dev 0.6.0 — Validation Report

Date: 2026-12-31

## Scope

This report covers source-level checks and isolated Kotlin component tests available in the current build environment. It does not claim that the Android application has been built or run on a device.

## Passed checks

- Android manifest, styles, colors and adaptive-icon XML parsed successfully with Python XML parser.
- MainActivity Kotlin parser pass produced no syntax diagnostics; this is not a full Android semantic compile because Android SDK classes are unavailable.

### DiskDepot local smoke test

Compiled `DiskImage.kt` and `DiskDepotRepository.kt` with Kotlin 1.9 against minimal Android/JSON API test doubles, then ran a local-file smoke test. Passed:

- Import a 3 MiB+ test image into a temporary DiskDepot root.
- Confirm the original source file remains unchanged.
- Verify the committed file against its SHA-256 manifest.
- Export a backup and compare exported bytes with the original content.
- Recover the managed entry from its manifest.
- Reject a pre-cancelled import.
- Delete only the managed copy and confirm repository scan no longer returns it.

Result: `PASS import/hash/verify/export/recovery/cancel/delete`.

### Disk-format signature probe

Compiled `DiskFormatInspector.kt` with Kotlin 1.9 against minimal Android API test doubles. Passed these bounded signature vectors:

- QCOW1 header.
- QCOW2 v3 header.
- VHDX file identifier.
- VMDK sparse header.
- VMDK text descriptor.
- QED signature.
- VDI signature.
- VHD footer (`conectix`).
- DMG UDIF trailer (`koly`).
- Extension/header mismatch warning.

Result: `9 header/footer vectors + mismatch test passed`.

These are signature probes only; they do not prove that the images are structurally valid, readable, writable, or bootable.

### Existing Stage1D samples

The bundled verification script checked the static ELF headers for:

- `neon_extended_smoke.elf`
- `fp16_smoke.elf`
- `call_chain.elf`

All were identified as ELF64 AArch64 ET_EXEC. This is static file validation only; no AArch64 machine code was executed in this environment.

## Not run / not verified

- Gradle sync or APK build: Gradle and Android SDK/NDK were unavailable.
- Rust `cargo test` or Android JNI build: Cargo/Rust were unavailable.
- Android ARM64 installation, real SAF Provider behavior, or UI rendering.
- Native JIT machine-code execution on a physical Android ARM64 device.
- Runtime benchmarking or any fixed percentage versus native performance.
- Full AArch64 Guest EL1/Software MMU, host page-protection SMC, multi-vCPU memory consistency.
- Runnable UEFI/ACPI platform, GICv3, NVMe, xHCI, display, networking, audio or GPU acceleration.
- Full disk-format parsers and block backends.
- Windows 10/11 ARM64 boot.

## Environment limitations

The available environment provided Kotlin 1.9 and Java, but not Gradle, Cargo/Rust, Android SDK/NDK, or a connected ARM64 Android device. The Kotlin component tests used minimal test doubles and are not substitutes for compilation against the Android SDK.

## Conclusion

JitaraVM Dev 0.6.0 is an incremental Android source snapshot. DiskDepot import/verify/export/recovery and bounded disk-signature probes passed isolated Kotlin tests. The project remains pre-alpha and cannot currently boot Windows ARM64.
