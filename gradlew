#!/usr/bin/env sh
# 轻量系统 Gradle 启动器（不是官方 Wrapper）；需要 PATH 中安装 Gradle 8.13。
set -eu
if ! command -v gradle >/dev/null 2>&1; then
  echo "Gradle not found. Install Gradle 8.13 and retry." >&2
  exit 127
fi
exec gradle "$@"
