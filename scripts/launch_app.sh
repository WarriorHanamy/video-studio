#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

if [ ! -x "$ROOT/target/release/video-studio" ]; then
  echo "[video-studio] Building release binary..."
  cargo build --release
fi

exec "$ROOT/target/release/video-studio" "$@"
