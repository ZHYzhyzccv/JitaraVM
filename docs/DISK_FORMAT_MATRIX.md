# Jitara Universal Disk Engine — Format Matrix

This document distinguishes catalogue/extension recognition, bounded signature probing, actual guest-byte readers, and writable overlays. These are separate capability levels.

## Dev 0.9.2 capability status

| Format | Catalogue / probe | Actual guest-byte read path | Writable path |
|---|---|---|---|
| RAW / IMG / BIN | Yes; RAW has no universal signature | Yes — Kotlin positional file reader; Rust RAW positioned-I/O primitive also exists | Rust file block primitive supports sector-aligned writes/flush; Jitara JournalOverlay provides an application-layer COW path. Neither is attached to Guest NVMe |
| QCOW2 v2/v3 | Yes; validated header subset | Yes — standalone, unencrypted, uncompressed standard L1/L2 tables; no backing file, external data file, extended L2, or snapshot selection; bounded L1/L2 metadata caches | Read-only base plus Jitara JournalOverlay COW sidecar; not a standard QCOW2 writer and not Guest NVMe |
| QCOW1 | Catalogue / bounded signature only | No | No |
| QED | Catalogue / bounded signature only | No | No |
| VHD / VPC | Catalogue / footer signature only | No | No |
| VHDX | Catalogue / header signature only | No | No |
| VDI | Catalogue / header signature only | No | No |
| VMDK | Catalogue / magic or descriptor-prefix probe only | No | No |
| Bochs | Extension catalogue only | No | No |
| CLOOP | Extension catalogue only | No | No |
| DMG | Catalogue / UDIF trailer signature only | No | No |
| Parallels HDD | Extension catalogue only | No | No |
| ISO | Optical-image catalogue only | No optical backend | No |

A successful signature probe is not a full parser. It does not validate all metadata tables, extents, backing chains, encryption, compression, or bootability.

## Bundled diagnostic fixture

`examples/disk_reader_demo.qcow2` is a tiny 64 KiB virtual-size fixture with a test MBR signature and label. It is **not bootable** and contains no operating system. Import it into DiskDepot and run the QCOW2 structure/data read check to validate the supported reader path.

## QCOW2 reader limits

`Qcow2BlockReader` supports QCOW2 v2/v3 with ordinary L1/L2 cluster mapping and zero/unallocated clusters. It rejects unsupported feature flags, encryption, backing files, compressed clusters, out-of-range table/data offsets, and malformed entries. It opens the active L1 table only; internal snapshot selection is not implemented. External data files and extended L2 entries are not supported.

## Jitara JournalOverlay

`JournalOverlay` is a private Jitara append-only copy-on-write journal, not a QEMU format and not a QCOW2 writer. It binds to the exact base SHA-256 and capacity, records 512-byte-aligned sectors with checksums, recovers an incomplete final record, and acquires an exclusive file lock. Dev 0.9.0 introduced a last-writer-wins extent index and coalesces contiguous overlay reads; Dev 0.9.1 hardens close semantics and adds randomized recovery testing. It remains a Kotlin DiskDepot adapter. Dev 0.9.9 adds a JNI `VirtualBlockDevice` adapter that passes RAW/QCOW2/JournalOverlay views into the default GuestMachine NVMe `BlockDevice`. The current native probe verifies one LBA0 READ through Admin/I/O queues and PRP DMA; it is not a persistent Windows boot path and does not constitute a complete NVMe write/flush compatibility test.

## Unified block-device abstraction

Dev 0.9.0 added a Kotlin `VirtualBlockDevice` interface used by RAW, QCOW2 and JournalOverlay. Dev 0.9.2 adds a JNI handle bridge for managed RAW/IMG/BIN files: Kotlin `NativeRawBlockDevice` calls the Rust `BlockDevice` implementation through bounded sector requests. Dev 0.9.9 adds a second JNI path which wraps the general Kotlin interface as a Rust `BlockDevice` and passes it to the actual default GuestMachine NVMe controller. The restricted QCOW2 reader remains read-only; JournalOverlay is the optional writable COW view. The integrated UI probe currently exercises LBA0 read/DMA, not a full OS disk session.

## Planned compatibility target

The long-term target remains broad compatibility with the disk image formats and relevant block drivers documented by QEMU, without linking QEMU or using QEMU TCG at runtime. Compatibility must be established per format version and feature. No unsupported format should be advertised as readable or writable merely because its extension is recognized.

## Required adapter contract

Each future format adapter must provide validated format/version probing, virtual size and sector geometry, bounded read/write operations, flush/barrier semantics, zero/discard semantics where supported, backing-chain validation, snapshot/overlay handling, corruption checks, and differential tests against independently generated fixtures.
