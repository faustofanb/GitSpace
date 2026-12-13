#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BIN="$ROOT/upstream/gitcomet/target/release/gitspace"
if [ ! -x "$BIN" ]; then
  BIN="$ROOT/upstream/gitcomet/target/debug/gitspace"
fi
if [ ! -x "$BIN" ]; then
  echo "GitSpace binary not found. Run scripts/build-desktop.sh first." >&2
  exit 1
fi
exec "$BIN" "$@"
