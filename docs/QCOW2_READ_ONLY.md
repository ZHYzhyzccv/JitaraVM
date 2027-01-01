# QCOW2 v2/v3 read-only guest-byte reader

Dev 0.8.0 adds `Qcow2BlockReader`, a Kotlin `ReadableVirtualDisk` implementation backed by positional `FileChannel` reads.

## Supported subset

- QCOW2 version 2 and 3.
- Standard cluster-based L1/L2 tables.
- Active L1 table only.
- Unallocated clusters read as zero.
- Supported v3 zero-cluster marker read as zero.
- Bounds checks for virtual capacity, L1 table, L2 table and data clusters.
- Bounded in-memory L2 table cache.

## Explicitly rejected / not implemented

- Encryption (legacy QCOW encryption and LUKS containers).
- Compressed clusters.
- Backing files / backing chains.
- External data files.
- Extended L2 entries.
- Internal snapshot selection.
- QCOW2 writes and metadata updates.

A successful read of LBA 0 does not prove that the image is Windows ARM64 or bootable. Since Dev 0.9.9, the Kotlin `Qcow2BlockReader` implements `VirtualBlockDevice` and can be attached through `JniVirtualBlockDevice` to the bounded Guest NVMe controller. The app's default hardware probe verifies LBA0 via PRP DMA; it does not prove Windows bootability or full QCOW2/Windows driver compatibility.
