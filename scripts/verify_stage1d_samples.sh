#!/usr/bin/env bash
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
OBJDUMP="${OBJDUMP:-llvm-objdump}"
READELF="${READELF:-readelf}"

require_word() {
  local dump="$1" word="$2" label="$3"
  if ! grep -Eiq "[[:space:]]${word}[[:space:]]" <<<"$dump"; then
    echo "FAIL: missing ${label} opcode ${word}" >&2
    exit 1
  fi
}
require_mnemonic() {
  local dump="$1" mnemonic="$2"
  if ! grep -Eiq "[[:space:]]${mnemonic}([[:space:]]|$)" <<<"$dump"; then
    echo "FAIL: missing instruction mnemonic ${mnemonic}" >&2
    exit 1
  fi
}

for sample in neon_extended_smoke fp16_smoke call_chain; do
  elf="$ROOT/examples/$sample.elf"
  test -s "$elf"
  "$READELF" -h "$elf" | grep -q 'Machine:.*AArch64'
  "$READELF" -h "$elf" | grep -q 'Type:.*EXEC'
  echo "PASS: $sample.elf is ELF64 AArch64 ET_EXEC"
done

neon="$($OBJDUMP -d "$ROOT/examples/neon_extended_smoke.elf")"
for mnemonic in dup ext rev16 rev32 rev64 trn1 trn2 zip1 zip2 uzp1 uzp2 addv smaxv sminv umaxv uminv smull umull ld1 ld2 ld3 ld4 st1 st2 st3 st4; do
  require_mnemonic "$neon" "$mnemonic"
done
# Vector-to-vector INS is printed as MOV alias by LLVM; verify its raw encoding.
require_word "$neon" '6e094420' 'INS vector lane-to-lane'
for word in 4c00a054 4c006054 4c002054; do
  require_word "$neon" "$word" 'ST1 multi-register form'
done

fp16="$($OBJDUMP -d "$ROOT/examples/fp16_smoke.elf")"
for word in 4e411402 4ec01422 6e411c02 6e403c22; do
  require_word "$fp16" "$word" 'FP16 arithmetic'
done

calls="$($OBJDUMP -d "$ROOT/examples/call_chain.elf")"
for mnemonic in bl blr ret; do require_mnemonic "$calls" "$mnemonic"; done
blr_count="$(grep -Eic '[[:space:]]blr[[:space:]]' <<<"$calls" || true)"
if (( blr_count < 3 )); then
  echo "FAIL: expected loop BLR plus cold/warm BLR pair, found ${blr_count}" >&2
  exit 1
fi

echo 'PASS: Stage1D ELF static instruction checks complete (no execution implied).'
