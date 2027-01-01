#!/usr/bin/env bash
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
OUT="$(mktemp -d)"
trap 'rm -rf "$OUT"' EXIT
cd "$ROOT"
kotlinc -language-version 2.0 \
  "$ROOT/app/src/main/java/com/droidwin/arm64/Qcow2BlockReader.kt" \
  "$ROOT/app/src/main/java/com/droidwin/arm64/DiskIoBenchmark.kt" \
  "$ROOT/app/src/main/java/com/droidwin/arm64/VirtualDiskOverlay.kt" \
  "$ROOT/app/src/main/java/com/droidwin/arm64/NativeBridge.kt" \
  "$ROOT/tools/android-stubs/ParcelFileDescriptor.kt" \
  "$ROOT/app/src/main/java/com/droidwin/arm64/NativeRawBlockDevice.kt" \
  "$ROOT/tools/qcow2-tests/Qcow2BlockReaderTest.kt" \
  -include-runtime -d "$OUT/qcow2-tests.jar"
java -jar "$OUT/qcow2-tests.jar"
