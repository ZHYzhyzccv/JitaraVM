# JitaraVM Unified Virtual Block Device — Dev 0.9.2

## Purpose

Dev 0.9.0 introduced a common Kotlin `VirtualBlockDevice` contract for the DiskDepot readers and writable journal overlay. Dev 0.9.2 added a separate JNI-backed RAW handle API. Dev 0.9.9 adds `JniVirtualBlockDevice`, which wraps any Kotlin `VirtualBlockDevice` as the Rust `BlockDevice` consumed by the actual default `GuestMachine` NVMe controller. The app can now attach RAW/QCOW2 bases or a JournalOverlay view and run a PCI/queue/PRP-DMA read probe.

## Contract

`VirtualBlockDevice` extends the byte-oriented `ReadableVirtualDisk` interface and exposes:

- `capacityBytes` and derived `sectorCount`;
- `logicalSectorSize` (currently 512 bytes for RAW and QCOW2 adapters);
- `writable` capability;
- bounded `readAt` / `writeAt` operations;
- `readSectors` / `writeSectors` helpers with LBA overflow and sector-alignment checks;
- explicit `flush`.

The immutable RAW and QCOW2 base adapters implement the same contract but report `writable=false` and reject writes. `JournalOverlay` reports `writable=true`, keeps the base immutable, and persists changed sectors to a Jitara-specific `.jovl` sidecar.

## Current adapters

| Adapter | Reads | Writes | Flush | Notes |
|---|---:|---:|---:|---|
| `RawFileDiskReader` | Yes | No | No-op | Positional `FileChannel` reads; requires 512-byte-aligned capacity |
| `Qcow2BlockReader` | Yes | No | No-op | Restricted QCOW2 v2/v3 standalone subset |
| `JournalOverlay` | Yes | Yes | Yes | 512-byte writes, checksummed append-only records, exact base SHA-256 binding, exclusive lock |
| `NativeRawBlockDevice` | Yes | No (managed adapter) | Yes | JNI handle over Rust `pread`; bounded 1 MiB aligned sector requests; managed base opened read-only |

## Dev 0.9.0 implementation improvements

- Journal sector mapping changed from one boxed map entry per 512-byte sector to a `TreeMap` of mapped extents. Overlapping writes split old extents with last-writer-wins semantics. Recovery reconstructs the same extent index.
- Consecutive overlay bytes are read as one coalesced payload segment where possible, avoiding a temporary byte array and file read for every individual sector.
- Extent count and coalesced read-segment counters are exposed for diagnostics.
- QCOW2 L1 metadata is cached when the active table is at most 8 MiB. L2 metadata is held in an LRU cache with a 16 MiB byte budget rather than a fixed number of tables. Big-endian table entries are decoded without allocating a `ByteBuffer` per entry.
- The UI can inspect the unified adapter geometry and read first/last logical sectors. It can benchmark the overlay-backed virtual view.
- The Rust RAW backend implements `BlockDevice`; Dev 0.9.2 exposes it through `DeviceRegistry` and a JNI handle ABI. Dev 0.9.3 adds the bounded NVMe model; Dev 0.9.4 adds PCI BAR0; Dev 0.9.5 adds ECAM/GuestSystemBus; Dev 0.9.7/0.9.8 add default VirtIO-Net; Dev 0.9.9 passes the Kotlin `VirtualBlockDevice` into the same GuestMachine NVMe controller through a JNI global-reference adapter. This is still a bounded software machine, not a full PCIe/IOMMU/Windows-compatible platform.

## Dev 0.9.1 lifecycle hardening

- `JournalOverlay.close()` is synchronized and idempotent.
- Read, write and flush reject use after close with an explicit I/O error.
- Extent overlap discovery uses a strict tail-map range after `floorEntry`, avoiding a duplicate scan of an extent keyed exactly at the replacement start.
- A deterministic 240-operation randomized test checks last-writer-wins behavior across repeated recovery against a byte-array reference model.

## Explicit boundaries

- Dev 0.9.9 provides a bounded Guest NVMe Admin/I/O queue + PRP-DMA probe over the shared Kotlin adapter. It is not a production or Windows-compatible NVMe implementation.
- `NativeRawBlockDevice` remains the older registry/FD API. `JniVirtualBlockDevice` is the separate adapter that bridges Kotlin RAW/QCOW2/JournalOverlay readers through `readAt`/`writeAt`/`flush` to Rust `BlockDevice`.
- The Jitara `.jovl` sidecar is not QCOW2 and cannot be consumed by QEMU or other virtual-machine formats.
- No standard QCOW2 write support is implemented.
- No native asynchronous I/O queue, multi-vCPU block scheduling, discard, write-zeroes, or guest flush/barrier wiring is implemented.
- `DiskIoBenchmark` measures the local Kotlin adapter path and Android page cache behavior; it does not measure Guest NVMe performance.

## Required next integration step

The DiskDepot → JNI → GuestMachine NVMe path is now connected for reads and writes through the `VirtualBlockDevice` capability contract. Next, expand end-to-end tests to include writes into JournalOverlay, NVMe WRITE/FLUSH/FUA completion and crash-recovery across native attachment lifetimes. Then retarget the Native JIT execution context to GuestMachine/MMU/GuestSystemBus and add the full EFI/Windows boot stack. Do not claim Windows bootability until Guest CPU + firmware + storage + interrupt + driver tests pass.

## Dev 0.9.2 Native RAW bridge

- Rust `DeviceRegistry` owns duplicated RAW file descriptors behind positive `jlong` handles.
- JNI methods provide open, sector read, sector write (only for a writable descriptor), flush, close and per-thread error retrieval.
- Per-handle mutex serializes I/O and close. Close flushes before invalidating the handle; failed flush leaves the handle open.
- JNI transfers are limited to 1 MiB. Kotlin `NativeRawBlockDevice` expands arbitrary byte reads into aligned 512-byte sector requests and uses a read-only descriptor for DiskDepot base images.
- DiskDepot exposes `openManagedNativeRawBlockDevice`; the UI offers a native first/last sector check for managed RAW/IMG/BIN images.

The bridge is not a Guest NVMe controller: no NVMe MMIO registers, submission/completion queues, PRP/SGL guest-DMA mapping, interrupt delivery or Guest FLUSH command path exists yet. The Kotlin QCOW2 reader and Jitara JournalOverlay are still outside this JNI ABI.
