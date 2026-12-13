#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BIN="$ROOT/target/release/gitspace-mcp"
if [ ! -x "$BIN" ]; then
  BIN="$ROOT/target/debug/gitspace-mcp"
fi
if [ ! -x "$BIN" ]; then
  export CARGO_HOME="$ROOT/.toolchains/cargo-home"
  export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-3}"
  (cd "$ROOT" && cargo build --bin gitspace-mcp)
  BIN="$ROOT/target/debug/gitspace-mcp"
fi
exec "$BIN" --workspace-root "${GITSPACE_WORKSPACE_ROOT:-$ROOT/../project/ifc}" "$@"
