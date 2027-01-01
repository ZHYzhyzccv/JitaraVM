# JitaraVM Dev 0.9.6 — Validation Report

## Changes included

- Connected the bounded `GuestCpu` fetch/data path to `Arm64Stage1Mmu` and `GuestSystemBus`.
- Added cross-page scalar translation and pre-translation before stores.
- Added MAIR Device execute-never behavior and explicit rejection of unsupported EL0/EL1 big-endian settings.
- Corrected exception vector class preservation and added banked SP_EL0/SP_EL1 handling tests.
- Connected the single-CPU GICv3 and Generic Timer PPI paths to Guest CPU IRQ delivery.
- Added ACPI DSDT PCIe root bridge resources matching the software ECAM and NVMe BAR0 apertures.
- Added EFI_MEMORY_DESCRIPTOR record generation and exposed it from GuestMachine.
- Rejected an initial CPU entry address that overlaps the ACPI table reservation.

## Checks actually executed in this environment

| Check | Result | Scope |
|---|---:|---|
| `python3 tools/verify_guest_platform_wiring.py` | 16/16 PASS | Static source wiring / regression-test presence |
| `python3 tools/verify_native_block_abi.py` | 7 PASS | Static Kotlin/JNI/Rust ABI name consistency |
| `python3 tools/verify_nvme_software_wiring.py` | 18/18 PASS | Static PCI/RAM/NVMe source wiring |
| `bash scripts/verify_stage1d_samples.sh` | 3/3 PASS | ELF64 AArch64 headers and static instruction checks; no execution |
| `python3 tools/verify_rust_delimiters.py` | 22/22 PASS | Lexical delimiter balance only; not a Rust parser/compiler |
| Android XML parse | 4/4 PASS | XML well-formedness only |
| Version / launcher / brand assets | 9/9 PASS | Version metadata and resource-reference consistency |
| Kotlin DiskDepot stub type-check | TIMEOUT at 180 s | Not counted as pass or test failure |
| QCOW2 JVM regression suite | TIMEOUT at 200 s | Not counted as pass or test failure |
| Rust/Cargo unit tests | NOT RUN | `rustc`/`cargo` not installed in environment |
| Android Gradle APK build | NOT RUN | Android SDK/NDK and Gradle not available |
| Android ARM64 real-device execution | NOT RUN | No device connection / runtime test |
| EDK2 firmware build or Windows boot | NOT RUN | No EDK2 build integration; firmware/boot services are not implemented |

The native source currently contains 232 `#[test]` declarations. This is an inventory count, not a passing-test count. The lexical delimiter scan caught and corrected one missing closing parenthesis in a newly added SCTLR alignment test before packaging. In particular, the new Rust tests for MAIR/device execute-never, endian rejection, PCI DSDT resources, EFI memory descriptors, and machine entry reservations have not been executed by Cargo.

## Important limitations

- The integrated machine CPU is a bounded interpreter subset. The existing Stage1D Native JIT runner is not retargeted to `GuestMachine`.
- The Stage-1 MMU is a bounded 4 KiB implementation, not a complete ARMv8-A MMU.
- GIC is single-CPU and reduced; no ITS/MSI-X or multi-core interrupt routing.
- NVMe interrupt wiring uses an internal SPI sink, not a PCI MSI-X transport.
- ACPI/EFI memory descriptors are generated, but there is no EDK2 binary, EFI System Table, Boot Services, GOP/Block I/O protocol, or Windows boot hand-off.
- JitaraVM cannot boot complete Windows 10/11 ARM64 in this version.

## Reproduction commands

```bash
python3 tools/verify_guest_platform_wiring.py
python3 tools/verify_native_block_abi.py
python3 tools/verify_nvme_software_wiring.py
bash scripts/verify_stage1d_samples.sh
bash tools/qcow2-tests/run.sh
bash tools/android-stubs/compile_diskdepot.sh
```

The last two Kotlin/JVM validation scripts are provided for environments with a compatible Kotlin/JVM setup; the latter timed out in the current environment and must be rerun elsewhere. Rust tests require Rust 1.77+ / Cargo, and Android build additionally requires JDK 17, Android SDK/NDK and Gradle 8.13.
