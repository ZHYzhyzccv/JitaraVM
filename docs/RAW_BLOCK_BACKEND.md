# RAW block backend — Dev 0.7.0

## Scope

`native/src/block_device.rs` introduces the first real positioned-I/O block backend in JitaraVM. It is intentionally limited to regular RAW disk files. It is not a QCOW2/VHD/VHDX/VMDK parser and is not yet attached to a Guest NVMe controller.

## API

- `RawBlockDevice::from_fd(fd, sector_size)` duplicates the borrowed descriptor with `F_DUPFD_CLOEXEC` and owns the duplicate. The caller must keep the original descriptor alive for the duration of the constructor call.
- Accepted logical sector sizes: 512 and 4096 bytes.
- The source must be a non-empty regular file whose byte length is divisible by the selected sector size.
- `geometry()` returns capacity, sector size/count, and whether the descriptor was opened writable.
- `read_sectors(lba, output)` uses `pread`, requires a non-empty sector-aligned output buffer, checks the entire range before I/O, and does not change the shared file offset.
- `write_sectors(lba, input)` uses `pwrite` with the same range/alignment checks and rejects read-only descriptors.
- `flush()` uses `fdatasync` for writable descriptors. Read-only descriptors have no pending writes and return success.

## Safety and ordering

- All Guest-provided LBAs and transfer lengths must be validated before dispatching to this backend.
- `read_sectors` and `write_sectors` are positioned I/O and do not depend on a shared seek pointer.
- `write_sectors` does not implicitly flush after every write. The future virtual controller must translate Guest flush/FUA/barrier semantics into an explicit `flush()` at the appropriate ordering point.
- This initial backend does not implement discard/TRIM, write-zeroes, asynchronous queues, request merging, a cache, snapshots, or a Guest NVMe protocol.
- Concurrent overlapping writes are not serialized by this type. A future block queue/controller must define ordering and locking before enabling multi-queue or multi-vCPU access.
- Only ordinary files are accepted. Pipes, content-provider proxy streams, block devices, and network descriptors are rejected by the regular-file check. For Android SAF sources, DiskDepot's app-private managed copy is the preferred path for this backend.

## Android integration

The app exposes **RAW 块层只读探测** for a selected RAW/IMG/BIN image. It opens the file read-only, passes its descriptor to JNI, and reads only LBA 0. The probe reports capacity and sector geometry. It never writes to the image and does not attach it to a VM.

## Tests added

Rust unit tests cover:

1. Positioned read/write round-trip and explicit flush.
2. Shared file cursor remains unchanged.
3. Unaligned buffers and out-of-range LBAs are rejected.
4. Read-only descriptors reject writes.
5. Non-sector-aligned capacity and unsupported sector sizes are rejected.
6. 4 KiB logical-sector geometry.

These tests are present in source. They have **not** been executed in this environment because Rust/Cargo is unavailable.

## Next implementation step

Wrap the block backend in a queue-based BlockDevice trait, define completion/error semantics, add RAW tests on Android ARM64, and only then connect the queue to a virtual NVMe controller. Add QCOW2 parsing as a separate adapter that maps Guest logical offsets to backing-file cluster offsets; do not treat QCOW2 as RAW.
