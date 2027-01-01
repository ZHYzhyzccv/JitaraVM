# JitaraVM VirtIO-Net default device profile (Dev 0.9.7)

## Default machine selection

`MachineConfig::default()` selects:

| Role | Default device | Current status |
|---|---|---|
| System disk | NVMe PCI function at 00:01.0 | Bounded controller model; not yet Windows-bootable |
| Network | Modern VirtIO-Net PCI function at 00:02.0 | Device model present; default backend is offline/link-down |
| Graphics | Disabled | GPU implementation is intentionally deferred until the core VM is complete |

This is a device-model default, not a claim that a full Windows VM or working network connection is already available.

## VirtIO PCI identity and resources

- PCI vendor/device ID: `1AF4:1041` (modern VirtIO network device).
- PCI class: Network controller (`02/00`), Type-0 endpoint.
- BDF: bus 0, device 2, function 0.
- BAR0: 64-bit non-prefetchable MMIO window at `0xF1000000`, length `0x4000`.
- GIC SPI used by the bounded legacy INTx model: GSI 48.
- NVMe occupies bus 0, device 1; its modeled INTx base GSI is 64.
- ACPI DSDT `_CRS` exposes both BAR windows; `_PRT` maps INTA for NVMe and VirtIO to the same GSI values used by the runtime models.

The PCI function exposes modern vendor capabilities for common configuration, notify, ISR and device configuration. It requires `VIRTIO_F_VERSION_1` and supports the MAC and STATUS feature bits. It exposes two split virtqueues: RX queue 0 and TX queue 1. Queue sizes are bounded to 64 entries in this implementation.

## Queue and DMA scope

The device validates descriptor tables, avail/used rings, queue alignment, Guest RAM ranges, descriptor chain length and index bounds. Indirect descriptors are rejected. TX reads a 10-byte virtio-net header followed by the Ethernet frame; RX writes the header and received frame into writable Guest descriptors. Used-ring entries and indexes are updated by the device model.

VirtIO PCI INTx is modeled as a level-held GIC SPI line. The line is asserted when ISR status becomes nonzero and deasserted when the guest reads the ISR register. This is a bounded single-CPU interrupt model, not a full PCIe MSI-X/ITS transport implementation.

## Network backend limitation

The default is `OfflineVirtioNetBackend`:

- `link_up()` returns false.
- TX descriptors are consumed/completed but outbound frames are dropped.
- RX has no packets to deliver.
- No Android user-mode NAT, DHCP, DNS forwarding, host socket bridge, TAP, VPN service, or Internet connectivity exists yet.
- No Windows ARM64 VirtIO driver package is bundled or automatically installed.

Therefore the device can be enumerated and its VirtIO transport/queue model can be tested, but the guest does **not** currently have a working network connection. A later network-backend milestone must add a host-side user-mode network service, packet parsing, address assignment, NAT/forwarding, DNS and lifecycle handling, then test with an actual Windows ARM64 VirtIO driver.

## Tests in source

`native/src/virtio_net.rs` includes tests for:

- PCI identity, class code and capability-list layout.
- 64-bit BAR sizing and assignment.
- VERSION_1 feature negotiation.
- queue ring alignment/overlap rejection.
- ISR/GIC level-line assertion and deassertion.
- offline link-down behavior.
- TX descriptor processing and used-ring completion.
- loopback backend RX path.

`native/src/guest_bus.rs`, `native/src/machine.rs` and `native/src/firmware.rs` add endpoint-enumeration, default-profile, BAR routing, `_CRS` and `_PRT` consistency tests. These Rust tests are source tests only until run with Cargo.

## Deferred GPU

`GraphicsControllerModel::Disabled` is the intentional default. No guest GPU device or Windows GPU driver is part of this milestone. Display/GPU acceleration is deferred until the CPU execution path, memory/exception model, firmware and storage/network device plumbing are stable.
