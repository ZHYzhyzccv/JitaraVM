#!/usr/bin/env python3
"""Create a tiny, non-bootable QCOW2 reader fixture for JitaraVM diagnostics."""
from pathlib import Path
import struct

ROOT = Path(__file__).resolve().parents[2]
OUT = ROOT / "examples" / "disk_reader_demo.qcow2"
CLUSTER = 512
VIRTUAL_SIZE = 64 * 1024
L1_OFFSET = 512
L2_0_OFFSET = 1024
L2_1_OFFSET = 1536
DATA_OFFSET = 2048
FILE_SIZE = DATA_OFFSET + CLUSTER
buf = bytearray(FILE_SIZE)

def put32(offset: int, value: int) -> None:
    struct.pack_into(">I", buf, offset, value)

def put64(offset: int, value: int) -> None:
    struct.pack_into(">Q", buf, offset, value)

# QCOW2 v3 header (conservative zero-feature header used by our read-only subset).
put32(0, 0x514649FB)       # magic
put32(4, 3)                # version
put64(8, 0)                # backing_file_offset
put32(16, 0)               # backing_file_size
put32(20, 9)               # cluster_bits => 512-byte cluster
put64(24, VIRTUAL_SIZE)    # virtual disk size
put32(32, 0)               # crypt_method
put32(36, 2)               # L1 table entries
put64(40, L1_OFFSET)       # L1 table offset
put64(48, 0)               # refcount table (not consumed by this reader fixture)
put32(56, 0)               # refcount table clusters
put32(60, 0)               # snapshot count
put64(64, 0)               # snapshots offset
put64(72, 0)               # incompatible features
put64(80, 0)               # compatible features
put64(88, 0)               # autoclear features
put32(96, 4)               # refcount order
put32(100, 104)            # header length

# Two L1 entries, each points at one standard L2 table.
put64(L1_OFFSET, L2_0_OFFSET)
put64(L1_OFFSET + 8, L2_1_OFFSET)

# Guest cluster 0 maps to the physical data cluster; all other clusters are unallocated.
put64(L2_0_OFFSET, DATA_OFFSET)

# Non-bootable test MBR-like sector: label and conventional 0x55AA signature.
mbr = bytearray(CLUSTER)
label = b"JITARAVM DISK READ DEMO - NOT A BOOTABLE OS"
mbr[0x180:0x180 + len(label)] = label
mbr[510:512] = b"\x55\xAA"
buf[DATA_OFFSET:DATA_OFFSET + CLUSTER] = mbr
OUT.write_bytes(buf)
print(f"Wrote {OUT} ({len(buf)} bytes, virtual size {VIRTUAL_SIZE} bytes)")
