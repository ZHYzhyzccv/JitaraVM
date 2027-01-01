#!/usr/bin/env bash
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
OUT="$(mktemp -d)"
trap 'rm -rf "$OUT"' EXIT
kotlinc -language-version 2.0 \
  "$ROOT/tools/android-stubs/AndroidStubs.kt" \
  "$ROOT/tools/android-stubs/AndroidUri.kt" \
  "$ROOT/tools/android-stubs/AndroidOs.kt" \
  "$ROOT/tools/android-stubs/ParcelFileDescriptor.kt" \
  "$ROOT/tools/android-stubs/AssetFileDescriptor.kt" \
  "$ROOT/tools/android-stubs/JsonStubs.kt" \
  "$ROOT/app/src/main/java/com/droidwin/arm64/DiskImage.kt" \
  "$ROOT/app/src/main/java/com/droidwin/arm64/Qcow2BlockReader.kt" \
  "$ROOT/app/src/main/java/com/droidwin/arm64/VirtualDiskOverlay.kt" \
  "$ROOT/app/src/main/java/com/droidwin/arm64/DiskIoBenchmark.kt" \
  "$ROOT/app/src/main/java/com/droidwin/arm64/NativeBridge.kt" \
  "$ROOT/app/src/main/java/com/droidwin/arm64/NativeRawBlockDevice.kt" \
  "$ROOT/app/src/main/java/com/droidwin/arm64/DiskDepotRepository.kt" \
  -d "$OUT/diskdepot-check.jar"
echo "DiskDepot/Kotlin type-check passed against minimal Android API stubs (not an Android Gradle build)."
