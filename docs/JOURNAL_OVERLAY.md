# Jitara JournalOverlay (experimental application-layer COW)

`JournalOverlay` provides a persistent append-only copy-on-write view over a `ReadableVirtualDisk`. It is a Jitara-private format (`.jovl`), not QCOW2 and not a QEMU image format.

## Format and behavior

- Header binds the overlay to base virtual capacity and the full 32-byte SHA-256 fingerprint.
- Writes are 512-byte aligned and split into bounded journal records.
- Each record stores guest offset, payload length, sector size and FNV-1a 64-bit checksum.
- Reads resolve each sector from the latest matching journal record or fall back to the read-only base.
- `flush()` forces the journal channel.
- Reopen scans records, validates checksums and truncates an incomplete final record.
- Only one writable session is allowed at a time through an exclusive file lock.
- Wrong base capacity or fingerprint is rejected.

## Safety constraints

The base image is never modified. The overlay must be kept together with its manifest and base image. A missing base, changed base identity, corrupt complete record, or invalid address causes an error rather than silent data substitution.

## Current limitations

This is an experimental Kotlin storage layer. Since Dev 0.9.9, an opened `JournalOverlay` implements the shared `VirtualBlockDevice` contract and can be passed through `JniVirtualBlockDevice` as the Rust Guest NVMe `BlockDevice`. MainActivity now exposes a Guest NVMe probe action on each COW overlay card. This is a software data-path attachment, not a Windows driver integration or production snapshot system. Full VM snapshots also require saving vCPU, RAM and device state, which this module does not do.
