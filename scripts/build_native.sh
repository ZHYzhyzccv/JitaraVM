#!/usr/bin/env bash
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
if ! command -v cargo >/dev/null 2>&1; then
  echo "错误：未找到 Cargo。请安装 Rust stable。" >&2
  exit 127
fi
if ! cargo ndk --version >/dev/null 2>&1; then
  echo "错误：未找到 cargo-ndk。执行：cargo install cargo-ndk" >&2
  exit 127
fi
if [[ -z "${ANDROID_NDK_HOME:-}" && -n "${ANDROID_SDK_ROOT:-}" ]]; then
  latest_ndk="$(find "$ANDROID_SDK_ROOT/ndk" -mindepth 1 -maxdepth 1 -type d 2>/dev/null | sort -V | tail -n 1 || true)"
  if [[ -n "$latest_ndk" ]]; then export ANDROID_NDK_HOME="$latest_ndk"; fi
fi
if [[ -z "${ANDROID_NDK_HOME:-}" ]]; then
  echo "错误：请设置 ANDROID_NDK_HOME 或 ANDROID_SDK_ROOT。" >&2
  exit 2
fi
mkdir -p "$ROOT/app/src/main/jniLibs"
cd "$ROOT/native"
cargo ndk -t arm64-v8a -o "$ROOT/app/src/main/jniLibs" build --release
