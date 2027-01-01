# Guest PCI / Physical Memory / NVMe DMA Integration (Dev 0.9.5)

## Implemented software path

`GuestRam` is a fixed allocation with a Guest Physical Address base and checked ranges. It implements `GuestPhysicalMemory`, the same trait used by NVMe PRP transfers. `GuestSystemBus` owns an `Arc<GuestRam>` and a PCI config/MMIO router. The NVMe controller is constructed with that same `Arc<GuestRam>`, so CPU-facing physical bus test operations and device DMA see the same byte store.

```text
Guest physical bus access ───────────────┐
                                         v
                                  GuestRam (fixed GPA window)
                                         ^
NVMe PRP1/PRP2 / PRP list DMA ────────────┘

Guest ECAM -> PCI config function -> BAR0 -> NVMe controller -> PRP -> GuestRam
                                                         |
                                                         v
                                                  Native BlockDevice
```

## Fixed address map in the probe

- RAM: GPA `0x0000_0000` through 2 MiB (exclusive end).
- ECAM: `0xE000_0000` through `0xE010_0000` (bus 0 only).
- NVMe BAR0: `0xF000_0000` through `0xF000_2000` (8 KiB).

`GuestSystemBus::new` rejects RAM overlap with reserved ECAM or BAR0. BAR0 assignment is deliberately fixed to the machine aperture until a general PCI resource allocator is added.

## DMA policy

NVMe PRP values are Guest Physical Addresses, not Guest Virtual Addresses. They are accepted only when the complete range is within `GuestRam`. ECAM and MMIO holes therefore cannot be used as DMA buffers. Existing PRP validation additionally rejects list/payload overlap and payload-to-payload aliasing before transfer. No host pointer escapes the `GuestPhysicalMemory` interface.

Zero-length `GuestRam` read/write operations still validate the GPA, preventing an invalid address from being accepted via an empty buffer. RAM allocation is fixed-size and does not move after construction.

## End-to-end read-only probe

The App diagnostic builds the above 2 MiB machine, accesses PCI config through ECAM, assigns BAR0, enables MSE/BME, sets up NVMe Admin and I/O queues through BAR0 and queue memory, submits READ LBA 0, and verifies the PRP DMA result through `GuestSystemBus` against a direct read of the same RAW file backend. The source disk is opened read-only.

## Exact boundary

This is not yet a general PCIe host bridge/root complex. It exposes only one bus and one NVMe endpoint. More importantly, the current Guest A64 execution engine is not connected to `GuestSystemBus`; CPU-side access is currently exercised by bus unit tests and the application diagnostic. `guest_mmu.rs` remains a page-map helper, not an ARMv8 Stage-1 table walker. There is no IOMMU, DMA page pinning, GIC/MSI-X delivery, Guest CPU interrupt path, EDK2/ACPI boot platform or Windows device-driver interaction.

## Test source inventory

- `guest_memory.rs`: 4 Rust tests.
- `guest_bus.rs`: 10 Rust tests, including ECAM enumeration, BAR/MSE/BME routing, address-map conflicts, shared RAM, MMIO/ECAM DMA rejection and end-to-end RAW READ.
- `pci_nvme.rs`: 5 Rust tests.
- `nvme.rs`: 47 Rust tests.

These 66 subsystem Rust tests are in source. They are not counted as passed unless they are compiled and executed by Cargo.
