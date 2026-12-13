#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
export RUSTUP_HOME="$ROOT/.toolchains/rustup-home"
export CARGO_HOME="$ROOT/.toolchains/cargo-home"
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-3}"

PROFILE="${1:-debug}"
echo "[GitSpace] Checking macOS memory pressure..."
memory_pressure -Q 2>/dev/null || memory_pressure 2>/dev/null | tail -n 2 || true

cd "$ROOT/upstream/gitcomet"
if [ "$PROFILE" = "release" ]; then
  rustup run 1.100.1 cargo build --release -p gitspace-app --bin gitspace
  rm -rf "$ROOT/upstream/gitcomet/target/release/GitSpace.app"
  echo "[GitSpace] Built: $ROOT/upstream/gitcomet/target/release/gitspace"
else
  rustup run 1.100.1 cargo build -p gitspace-app --bin gitspace
  rm -rf "$ROOT/upstream/gitcomet/target/debug/GitSpace.app"
  echo "[GitSpace] Built: $ROOT/upstream/gitcomet/target/debug/gitspace"
fi
