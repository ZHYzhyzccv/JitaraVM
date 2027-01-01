# JitaraVM NVMe Software Controller Model

## Scope

`native/src/nvme.rs` contains a bounded NVMe controller software model; `native/src/pci_nvme.rs` wraps it with a Type-0 PCI configuration header and a 64-bit BAR0 software adapter. In Dev 0.9.5, `native/src/guest_memory.rs` and `native/src/guest_bus.rs` add a fixed GuestRam and a one-bus ECAM/physical-bus router. The controller and bus share the same `Arc<GuestRam>`, and the app probe uses a temporary, read-only RAW backend.

The diagnostic now routes through Guest ECAM, PCI configuration assignment, Memory Space Enable, Bus Master Enable, BAR0, and a one-bus `GuestSystemBus`. The controller and the bus share the same fixed `GuestRam`; PRP DMA therefore reads/writes the same RAM bytes visible through the Guest physical bus. It remains a software bus/model and is **not** attached to a running Guest CPU or a complete ARM64 MMU, and it cannot boot Windows.

## Implemented subset

- MMIO-style register reads/writes for CAP, VS, INTMS, INTMC, CC, CSTS, AQA, ASQ, ACQ and queue doorbells. Dev 0.9.4 adds a software PCI Type-0 configuration function and 64-bit BAR0 forwarding wrapper; Dev 0.9.5 routes it through one-bus ECAM and shared GuestRam; reserved/unimplemented optional register reads in the supported 32-bit path return zero.
- Controller enable/disable, supported configuration validation, fatal-status reporting, and normal/abrupt shutdown notification states.
- Admin Submission/Completion Queues and one I/O Submission/Completion Queue pair. Queue memory is contiguous, 4 KiB aligned, validated against the `GuestPhysicalMemory` contract, and bounded to 64 entries.
- Identify Controller, Identify Namespace and Active Namespace List; bounded baseline Error Information and SMART/Health log pages; selected Get/Set Features.
- Create/Delete I/O Submission/Completion Queue commands, including queue ordering and command-sequence checks.
- NVM Read, Write and Flush for one namespace. The implementation accepts the supported LR/FUA subset; Read DSM hints are accepted but ignored. FUA flushes the backend at the model's completion boundary. Metadata, protection information and directive fields are not supported.
- PRP1 and PRP2, plus one PRP-list page. All destination/source DMA ranges are preflight-validated before data transfer; PRP-list/data overlap and data-segment aliases are rejected. SGL, fused commands and chained PRP-list pages are rejected. Maximum data transfer is 1 MiB.
- Polling mode by default. A future interrupt integration can register `NvmeInterruptSink`; the current model accepts only vector 0. Since no NVMe transport binding exists, Create I/O CQ's transport-specific IV field must be zero even when interrupts are disabled.
- The Number of Queues feature is issued before I/O queue creation. The model allocates one I/O SQ and one I/O CQ, reported as zero-based values `0/0`; setting the feature after queue creation returns Command Sequence Error. A request value of `0xFFFF` in either 16-bit field is rejected.
- VWC is reported as absent (`VWC=0`). The optional Volatile Write Cache Set/Get Feature is therefore rejected.
- Delete I/O SQ refuses to silently discard pending commands in this synchronous prototype; the SQ must be drained before deletion. Delete I/O CQ is rejected while its associated SQ still exists.

## App diagnostic path

The DiskDepot NVMe model self-test is available for managed RAW/IMG/BIN files only. It:

1. opens the selected managed image read-only through the native RAW block registry;
2. creates one fixed 2 MiB `GuestRam` allocation and passes the same allocation to both the NVMe controller and `GuestSystemBus`;
3. constructs the one-bus ECAM root, enumerates the NVMe Type-0 function, assigns its reserved BAR0 and enables Memory Space + Bus Master through ECAM;
4. sends controller register accesses through the Guest physical BAR0 aperture;
5. issues Identify Controller and Identify Namespace and creates one polling I/O CQ/SQ pair;
6. submits NVMe Read for LBA 0 using PRP1;
7. reads the DMA result through the same Guest physical bus and compares it with a direct read from the same RAW backend; and
8. closes the temporary native block handle.

The diagnostic does not write to the source image.

## Not implemented / not claimed

- A general-purpose PCIe root complex, multiple buses/bridges, dynamic BAR resource allocator, PCIe link/reset behavior, or real PCIe transport binding. The current root exposes only bus 0, a fixed ECAM aperture and one fixed NVMe BAR0.
- Guest CPU integration. `GuestSystemBus` is a software physical bus API, but the current A64 runner/translator does not route its memory operations through this bus.
- Complete ARM64 Stage-1 page-table walking, TTBR/TCR/MAIR/ASID/TLB integration, IOMMU behavior, DMA remapping, page pinning or concurrent Guest memory remapping. NVMe PRPs are Guest Physical Addresses and resolve only into the fixed RAM allocation.
- GICv3 delivery, MSI/MSI-X, interrupt remapping, Windows storage-driver interaction, or a Windows boot path.
- Multiple namespaces or multiple I/O queue pairs.
- SGL, chained PRP lists, non-contiguous queues, metadata buffers, protection information, directives, reservations, Namespace Management, Format NVM, Dataset Management command, Zoned Namespace commands, or full SMART/error accounting.
- Full NVMe Base / NVM Command Set conformance.

The controller currently reports an NVMe 2.0-style revision and implements only a deliberately small subset. NVM Express lists Base Specification 2.4 and NVM Command Set 1.3 as current revisions. The model is not claimed to conform to those complete specifications. Its queue/feature behavior was checked against the public NVM Express Base and NVM Command Set definitions for the relevant fields. See the [official NVMe Base Specification page](https://nvmexpress.org/specification/nvm-express-base-specification/) and [NVM Command Set page](https://nvmexpress.org/specification/nvm-command-set-specification/).

## Source tests

Rust source test inventory for the storage/PCI path: 47 tests in `nvme.rs`, 5 in `pci_nvme.rs`, 4 in `guest_memory.rs`, and 10 in `guest_bus.rs` (66 total). The full native crate also contains tests in the JIT/translator and other modules. Rust/Cargo is unavailable in the current build environment, so these tests were **not executed** for this delivery.


## Specification baseline

The NVM Express official specification pages currently list Base Specification 2.4, NVM Command Set 1.3, and NVMe over PCIe Transport 1.4 in the specification set released in August 2026. This controller remains a deliberately bounded prototype and is not a full implementation of those specifications. Reference pages:

- https://nvmexpress.org/specification/nvm-express-base-specification/
- https://nvmexpress.org/specification/nvm-command-set-specification/
- https://nvmexpress.org/specification/nvme-over-pcie-transport-specification/
