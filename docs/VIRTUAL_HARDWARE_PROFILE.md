# JitaraVM Default Virtual Hardware Profile

This document is the authoritative default hardware contract for the current pre-alpha GuestMachine model.

## Defaults

| Device role | Default model | Current state |
|---|---|---|
| System disk controller | PCI NVMe | Bounded software controller model; not yet a complete Windows-bootable NVMe/PCIe implementation |
| Network controller | Modern VirtIO-Net PCI | Device model enumerates at 00:02.0 (`1AF4:1041`); bounded split RX/TX queues and Guest DMA validation |
| Graphics controller | Disabled | GPU work is intentionally deferred until CPU, MMU, firmware, block I/O, and device core work is complete |

## VirtIO-Net limitations

The default backend is `OfflineVirtioNetBackend`. It reports link-down, consumes/drops transmitted frames, and provides no received packets. This build does not implement Android user-mode NAT, DHCP, DNS forwarding, host socket bridging, or Internet connectivity. It also does not bundle or install a Windows ARM64 VirtIO network driver. The presence of a VirtIO-Net PCI function does not mean Windows can already load a driver or access a network.

The current device model is bounded: split virtqueues only; two queues (RX and TX); no MSI-X/ITS; no multiqueue; no indirect descriptors; no checksum/GSO offload; limited PCI configuration and BAR model. Interrupt notification uses the modeled level-held GIC SPI and ISR read-to-deassert behavior.

## NVMe / DiskDepot attachment

NVMe is the default Guest system-disk controller. Dev 0.9.9 adds a JNI `JniVirtualBlockDevice` adapter that wraps DiskDepot's Kotlin `VirtualBlockDevice` as the Rust `BlockDevice` supplied to `GuestMachine`. This maps sector reads, writes and flushes to Kotlin `readAt`, `writeAt` and `flush`, so RAW/IMG/BIN and QCOW2 format readers can use the same NVMe controller path. An opened JournalOverlay also conforms to the same interface; MainActivity's COW overlay cards now call the same native probe with the exact `overlayPath`, so the LBA0 read reflects the overlay virtual view rather than the base file alone.

The current Android diagnostic opens a managed disk and verifies a real NVMe READ of LBA0 through GuestMachine's ECAM, BAR0, Admin/I/O queues, PRP DMA and shared Guest RAM. This proves the data path for the probe; it is not a long-running guest boot or Windows filesystem/driver compatibility test. Writes are governed by the `VirtualBlockDevice.writable` contract, and read-only base images continue to reject writes unless a writable overlay is mounted.

## GPU policy

`GraphicsControllerModel::Disabled` is intentional. Do not add a virtual GPU or claim Windows GPU acceleration until the core Native JIT, Guest memory/exception, firmware, storage, and network foundations are integrated and validated.

## Runtime execution status

The current `GuestMachine` CPU uses a bounded interpreter subset through the Stage-1 MMU and `GuestSystemBus`. The older Stage1D Native JIT runner has not yet been retargeted to this machine/bus context. There is no runnable EDK2 firmware, EFI Boot Services, Windows Boot Manager hand-off, or complete Windows 10/11 ARM64 boot path.
