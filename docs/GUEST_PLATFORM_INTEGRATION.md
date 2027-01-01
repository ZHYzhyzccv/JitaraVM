# JitaraVM Dev 0.9.6 — Guest Platform Integration

## Summary

Dev 0.9.6 connects the five software bring-up areas that previously existed as separate prototypes. The resulting `GuestMachine` is a **bounded, single-vCPU, interpreter-based platform model**. It is not yet a Windows-bootable VM.

## 1. Guest CPU → GuestSystemBus

`GuestMachine` creates one `GuestRam`, one `GuestSystemBus`, one NVMe controller using that same RAM for PRP DMA, one GIC instance, a Generic Timer, the ACPI tables and one `GuestCpu`.

The machine CPU path now:

- Fetches an instruction using `Arm64Stage1Mmu::translate(..., Execute, ...)`.
- Fetches instruction bytes through `GuestSystemBus` at the translated physical address.
- Routes scalar data reads and writes through the same MMU and physical bus.
- Routes physical MMIO to the software PCI/ECAM/NVMe or GIC register windows.
- Services selected TLBI, barriers, WFI/WFE, system-register and ERET operations.

**Boundary:** this path uses a finite A64 interpreter subset. The existing Stage1D Native JIT/ELF runner still uses its legacy execution context and has not been retargeted to `GuestMachine`, its bus, or this MMU. Unsupported A64 operations are not silently claimed as implemented.

## 2. ARM64 Stage-1 MMU

The current walker supports:

- 4 KiB granule, 1–4 translation levels, L1/L2 block descriptors and L3 page descriptors.
- TTBR0/TTBR1 selection, T0SZ/T1SZ, IPS, ASID/A1/ASID-size tagging.
- TLB lookup, full/ASID/VA invalidation.
- AF, AP, APTable, PXN, UXN, PXNTable, UXNTable, PAN and WXN checks.
- EPD0/EPD1 translation-fault behavior.
- MAIR attribute-index lookup; Device memory is data-accessible according to page permissions but execute-never.
- SCTLR alignment checking for supported scalar accesses.
- Cross-4-KiB-page scalar access splitting; every segment is translated independently. Stores translate all segments before writing any segment.
- Page-table descriptor reads are restricted to ordinary Guest RAM, not ECAM or MMIO.

Unsupported configurations are rejected, including big-endian EL0/EL1, TBI, hardware AF/dirty updates, LPA2/DS, non-4-KiB granules, and other modes not implemented by the walker.

## 3. Guest Exception Engine

The current AArch64 EL0/EL1 model includes:

- VBAR_EL1 vector selection for lower-EL and current-EL exceptions.
- Separate synchronous, IRQ, FIQ and SError vector classes.
- ELR_EL1, SPSR_EL1, ESR_EL1 and FAR_EL1 handling for implemented exceptions.
- Banked SP_EL0/SP_EL1 save/switch/restore behavior.
- ERET to supported EL0/EL1 modes; reserved return modes are rejected.
- SVC/HVC/SMC/BRK, instruction/data abort, PC alignment and undefined instruction paths.

It does not implement EL2/EL3, AArch32, full debug exception behavior, full SError syndrome detail, security-state transitions or the complete ARM exception model.

## 4. NVMe interrupt delivery

The single modeled NVMe controller uses an internal interrupt sink to raise SPI 64 (vector zero) in the one-CPU GIC model. The Guest CPU samples an unmasked Group-1 pending interrupt, enters the correct EL1 IRQ vector, and leaves IAR acknowledgement and EOI to guest ICC_IAR1_EL1 / ICC_EOIR1_EL1 accesses. The Generic Timer asserts level-sensitive physical/virtual EL1 timer PPIs, and its GSIV values are sourced from the same platform configuration used to build GTDT.

**Boundary:** this is not PCI MSI/MSI-X. There is no GIC ITS, LPI, MSI translation, full PCIe transport binding, multi-CPU redistributor topology, or complete interrupt priority/preemption model. NVMe is still a bounded software controller with one endpoint, one namespace and one I/O queue pair.

## 5. ACPI / UEFI platform data

The ACPI installer writes checksummed RSDP, XSDT, FADT, DSDT, MADT, GTDT, MCFG and PPTT tables into the shared Guest RAM. DSDT now includes:

- One `ACPI0007` processor device.
- A PCIe root bridge (`PNP0A08`, compatible ID `PNP0A03`).
- `_CBA` matching the Guest ECAM base.
- `_CRS` bus-number and fixed NVMe BAR0 MMIO resource descriptors matching the software GuestSystemBus.

PSCI SMC/HVC selection is shared by the runtime handler and FADT ARM_BOOT_ARCH. The platform also produces an ACPI 2.0 Configuration Table entry descriptor and a sorted, overlap-checked memory map. The memory map can be serialized to 40-byte ARM64 `EFI_MEMORY_DESCRIPTOR` records with Conventional, ACPI Reclaim and MMIO types.

**Boundary:** this is platform description data, not an EDK2 firmware binary. There is no live EFI_SYSTEM_TABLE, EFI_BOOT_SERVICES, Runtime Services, PEI/DXE, GOP, EFI Block I/O, PCI Root Bridge I/O protocol, Secure Boot, EFI application loader or Windows Boot Manager hand-off. ACPI discovery data alone cannot boot Windows.

## Test inventory

Focused Rust unit tests are present in `guest_cpu.rs`, `arm64_mmu.rs`, `guest_exception.rs`, `gicv3.rs`, `guest_timer.rs`, `psci.rs`, `firmware.rs` and `machine.rs`. The current native crate contains 232 `#[test]` declarations. These source tests are **not counted as passed** because this environment has no `rustc` or `cargo`.

A separate source-wiring checker is available:

```bash
python3 tools/verify_guest_platform_wiring.py
```

It verifies source-level integration and the presence of regression tests only. It is not a Rust compile or test execution.

## Current product boundary

JitaraVM Dev 0.9.6 remains pre-alpha and cannot boot complete Windows 10/11 ARM64. The next high-risk work is to retarget the Native JIT runner to this machine context, complete ARM64 instruction and system-register semantics, implement a real PCIe/interrupt transport, and integrate a real ARM64 UEFI firmware such as an appropriately configured EDK2 build.
