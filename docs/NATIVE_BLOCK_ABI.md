# JitaraVM Native Block Device ABI — Dev 0.9.2

## Scope

Dev 0.9.2 adds the first Kotlin-to-Rust block-device handle bridge for managed RAW/IMG/BIN images. The Kotlin adapter implements `VirtualBlockDevice` by calling a Rust registry that owns a duplicated regular-file descriptor and performs positioned `pread`/`pwrite` I/O.

This closes the previous split between a Kotlin disk interface and a standalone Rust `BlockDevice` trait for the RAW path. It does **not** implement QCOW2 in Rust. Dev 0.9.9 adds a separate JNI adapter over Kotlin `VirtualBlockDevice` and connects that interface to the default GuestMachine NVMe backend.

## JNI surface

`NativeBridge` exposes these functions:

| JNI method | Contract |
|---|---|
| `nativeOpenRawBlockDevice(fd, sectorSize)` | Duplicates a borrowed FD, opens a registry handle, returns `OK|handle|capacity|sectorSize|writable` or `ERR|message` |
| `nativeReadBlockSectors(handle, lba, byteCount)` | Returns a Java byte array or `null` on error |
| `nativeWriteBlockSectors(handle, lba, byte[])` | Performs a bounded, sector-aligned write; only possible when the FD was opened read/write |
| `nativeFlushBlockDevice(handle)` | Persists pending writes via `fdatasync` |
| `nativeCloseBlockDevice(handle)` | Flushes, closes the entry and invalidates the handle |
| `nativeGetLastBlockDeviceError()` | Returns the last synchronous JNI block error on the calling thread |

Transfers are limited to 1 MiB per JNI call. For writes, JNI checks the Java byte-array length before copying it into a Rust buffer, preventing oversized calls from allocating an unbounded temporary vector. The native backend checks sector alignment, overflow, capacity boundaries, descriptor access mode and regular-file status. The Android adapter uses a read-only `ParcelFileDescriptor`, so the DiskDepot base image cannot be modified through this adapter.

## Lifecycle and concurrency

- `RawBlockDevice::from_fd` duplicates the incoming descriptor with `F_DUPFD_CLOEXEC`; Kotlin may close the temporary `ParcelFileDescriptor` immediately after open.
- Handles are monotonically allocated positive `jlong` values and stored in a process-wide registry.
- Each registry entry serializes device I/O and close with a mutex.
- Close marks the entry unavailable before it is removed, so calls that already acquired an entry cannot start new I/O after close.
- Writable handles are flushed before close. On flush failure, the handle remains registered so the caller can report or retry the close.
- Error details are kept thread-local because Kotlin calls the failing operation and `nativeGetLastBlockDeviceError()` synchronously on the same worker thread.

## Kotlin adapter

`NativeRawBlockDevice` implements the shared Kotlin `VirtualBlockDevice` interface. It can satisfy arbitrary byte-range reads by expanding them to aligned 512-byte sector requests and copying the requested subrange. Reads are split into bounded transfers no larger than 1 MiB. Writes are deliberately rejected by the current managed adapter because the base image is opened read-only; writable Guest storage must use a separately managed overlay/backend.

DiskDepot exposes `openManagedNativeRawBlockDevice` for managed RAW/IMG/BIN files. The app adds a diagnostic action that reads the first and last logical sectors through this native bridge.

## Validation

- Kotlin adapter behavior tests cover unaligned reads, multi-call bounded reads, range errors, native error propagation and idempotent close.
- The DiskDepot Kotlin source compiles against minimal Android API stubs.
- Static ABI consistency checks verify that every newly declared Kotlin native method has a matching Rust JNI symbol.
- Rust/Cargo compilation and unit tests are not claimed in environments without the Rust toolchain.
- Android Gradle APK build and ARM64 device execution are separate required checks.

## Not yet implemented

- No Guest NVMe controller, submission/completion queue or doorbell MMIO.
- No guest physical-memory PRP/SGL mapping.
- No NVMe FLUSH command completion path.
- No multi-queue scheduling, interrupt delivery or Guest DMA model.
- No native QCOW2 reader/writer. The restricted QCOW2 reader remains in Kotlin.
- The Jitara JournalOverlay remains an application-layer sidecar and is not exposed as a native Guest block device.
