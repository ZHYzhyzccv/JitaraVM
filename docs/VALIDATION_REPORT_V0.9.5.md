# JitaraVM Dev 0.9.5 — Validation Report

## Changes

- Added `GuestRam`, a fixed Guest Physical RAM allocation implementing the NVMe `GuestPhysicalMemory` contract.
- Added a one-bus `GuestPciRootComplex` with ECAM routing, BDF decode and absent-function all-ones behavior.
- Added `GuestSystemBus` routing for RAM, ECAM and the fixed NVMe BAR0 MMIO window. RAM overlap with ECAM/BAR ranges is rejected.
- The NVMe controller and system bus now share the same `Arc<GuestRam>`. PRP DMA resolves to that RAM and cannot address ECAM/BAR MMIO holes.
- The read-only in-app diagnostic now follows ECAM → PCI config → BAR0 → NVMe Admin/I/O queues → PRP DMA → shared GuestRam → Native RAW and compares LBA 0 byte-for-byte.
- GuestRam zero-length operations now validate the supplied GPA range.
- App diagnostic label and version metadata updated to Dev 0.9.5.

## Checks actually executed in this environment

- `python3 tools/verify_nvme_software_wiring.py`: **18/18 passed**. This is a source-text consistency check, not a Rust compile or runtime execution.
- `python3 tools/verify_native_block_abi.py`: **passed**, 7 Kotlin declarations matched to Rust JNI exports. Static consistency only.
- `./scripts/verify_stage1d_samples.sh`: **3/3 passed**. ELF64/AArch64 file and instruction metadata checks only; generated code was not executed.
- Python Android XML parse: **4/4 XML files passed**.
- App metadata/branding consistency: **5/5 checks passed** (versionCode/versionName, UI version label, diagnostic label and official logo resources).
- `./tools/qcow2-tests/run.sh`: **not completed**; the process was terminated at the 120-second attempt and again at the 300-second attempt. No pass count is claimed.
- `./tools/android-stubs/compile_diskdepot.sh`: **not completed**; terminated at the 180-second execution limit. No type-check pass is claimed for this turn.

## Source test inventory (not executed)

The native crate contains **152** Rust `#[test]` functions: block_device 6, block_registry 3, code_cache 5, elf_runner 17, guest_bus 10, guest_memory 4, guest_mmu 4, image 1, lib 1, native_lowering 22, nvme 47, pci_nvme 5, translator 27. The PCI/RAM/NVMe subsystem subset is **66** (47 + 5 + 4 + 10). The source inventory is not a test-pass result.

## Not verified

- Rust/Cargo compilation and execution of any Rust unit tests, because the current environment has no Rust toolchain.
- Android Gradle/APK build; Android SDK/NDK and Gradle are unavailable.
- JNI execution on a real Android ARM64 device.
- Guest CPU integration with `GuestSystemBus`; complete ARM64 Stage-1 page tables; TTBR/TCR/MAIR/ASID/TLB behavior; IOMMU or DMA remapping; GIC/MSI-X; general PCIe bridge/resource enumeration.
- EDK2/UEFI/ACPI boot platform, Windows 10/11 ARM64 boot, and performance claims.

## Capability boundary

Dev 0.9.5 crosses the software-model boundary from an isolated NVMe memory buffer to a shared fixed Guest physical RAM + one-bus ECAM/BAR address map. It does not yet constitute a complete Guest machine bus attached to a running Windows Guest. JitaraVM remains pre-alpha and cannot boot complete Windows 10/11 ARM64.
