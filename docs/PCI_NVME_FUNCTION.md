# JitaraVM Guest PCI / ECAM / NVMe Function (Dev 0.9.5)

## Scope

Dev 0.9.5 adds a bounded, one-bus software physical-address map in `native/src/guest_bus.rs`. It connects a Guest ECAM window, one PCI NVMe endpoint, its fixed BAR0 MMIO aperture, and a fixed Guest RAM allocation. The NVMe controller's `GuestPhysicalMemory` implementation is the same `Arc<GuestRam>` object exposed to physical bus RAM accesses.

This is a software machine-bus prototype. It is not a complete PCIe root complex, not a hardware transport, and is not yet connected to a Guest CPU or full ARM64 MMU.

## Address map

| Region | Address | Size | Notes |
|---|---:|---:|---|
| Guest RAM in current diagnostic | `0x0000_0000` | 2 MiB | Fixed-size RAM used by bus and NVMe DMA |
| ECAM | `0xE000_0000` | 1 MiB | Bus 0 only, 256 devices × 8 functions × 4 KiB config space |
| NVMe BAR0 | `0xF000_0000` | 8 KiB | Fixed 64-bit, non-prefetchable aperture |

The machine constructor rejects RAM that overlaps ECAM or the BAR0 aperture. BAR relocation is constrained to the reserved address. This deliberately avoids pretending that a general PCI resource allocator or bridge hierarchy exists.

## PCI endpoint model

`native/src/pci_nvme.rs` models a Type-0 configuration header with an experimental `1D1D:0001` ID (not a production-assigned vendor ID), NVMe mass-storage class code, 64-bit BAR0 sizing, Memory Space Enable (MSE), and Bus Master Enable (BME). `GuestPciRootComplex` routes ECAM addresses to BDF 00:01.0; absent functions read all ones and ignore writes. BAR0 accesses forward to the bounded NVMe controller.

## Guest physical memory and DMA

`GuestRam` is a fixed-size boxed allocation protected by a read/write lock. It implements the NVMe `GuestPhysicalMemory` contract. `GuestSystemBus` uses the same allocation for normal physical RAM reads/writes. The controller receives `Arc<GuestRam>` directly, so PRP DMA and bus RAM access observe the same bytes. PRP addresses are Guest Physical Addresses and are accepted only when fully contained in RAM; ECAM and BAR MMIO holes are never valid DMA targets. Address overflow, out-of-range ranges, and aliased/overlapping PRP payload segments are rejected before transfer.

This does **not** perform Guest virtual-address translation for DMA. There is no IOMMU, page pinning, concurrent remapping, or device-specific DMA address translation. It models a simple identity Guest-physical-to-RAM layout.

## End-to-end diagnostic

`nativeProbeNvmeModel` now follows this path using a temporary read-only RAW backend:

1. Construct a 2 MiB `GuestRam` at GPA 0.
2. Construct the NVMe controller with that exact `GuestRam` object.
3. Construct the PCI function, one-bus ECAM root and `GuestSystemBus`.
4. Read the endpoint ID through ECAM and assign the reserved BAR0.
5. Enable MSE and BME through the PCI Command register.
6. Program controller registers and doorbells via the Guest physical BAR0 address.
7. Submit Identify and Create I/O Queue commands through queue memory in GuestRam.
8. Submit READ LBA 0; the controller resolves PRP addresses against the same GuestRam.
9. Read the resulting bytes through `GuestSystemBus` and compare them byte-for-byte with a direct Native RAW backend read.

The diagnostic is read-only with respect to the source disk. It verifies the software ECAM → BAR0 → NVMe → PRP → shared Guest RAM → RAW backend path. It does not run a Guest CPU.

## Remaining limitations

- One PCI bus, one NVMe endpoint and a fixed BAR address; no general PCI bridge hierarchy or resource allocator.
- No PCIe link/transport, reset sequencing, ECAM integration into a Guest CPU address translation path, or OS enumeration test.
- No Guest CPU instruction execution against `GuestSystemBus`; no real Guest Stage-1 page-table walker/TTBR/TCR/ASID/TLB integration.
- No IOMMU, DMA remapping, memory pinning or concurrent Guest-memory map updates.
- No MSI/MSI-X or GIC interrupt delivery; the diagnostic uses polling.
- The NVMe controller itself implements only the bounded subset described in `NVME_CONTROLLER_MODEL.md`; this is not full NVMe specification compliance.
- No UEFI/ACPI platform, Windows storage-driver interaction or Windows 10/11 ARM64 boot.

## Tests

`guest_memory.rs` contains four GuestRam tests and `guest_bus.rs` contains ten bus/ECAM/DMA integration tests. `pci_nvme.rs` contains five PCI-function tests. `nvme.rs` contains 47 NVMe controller tests. These Rust tests are present in source; they were not executed in the current environment because `rustc`/`cargo` are unavailable. Static source wiring checks are documented in `VALIDATION_REPORT_V0.9.5.md`.
