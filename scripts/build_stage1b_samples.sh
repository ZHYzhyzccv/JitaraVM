#!/usr/bin/env bash
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
CLANG="${CLANG:-clang}"
OUT="$ROOT/examples"
for sample in fp_smoke exclusive_smoke atomic_smoke loop_bench; do
  "$CLANG" --target=aarch64-linux-gnu -fuse-ld=lld -nostdlib -static \
    -Wl,-e,_start -Wl,-Ttext=0x400000 \
    "$OUT/$sample.S" -o "$OUT/$sample.elf"
  echo "built $OUT/$sample.elf"
done
