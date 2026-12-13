#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
UPSTREAM_DIR="$ROOT/upstream/gitcomet"
COMMIT="$(tr -d '[:space:]' < "$ROOT/patches/UPSTREAM_COMMIT")"
PATCH="$ROOT/patches/gitcomet-upstream.patch"

if [ -d "$UPSTREAM_DIR/.git" ]; then
  echo "[GitSpace] upstream/gitcomet already exists at $UPSTREAM_DIR"
  exit 0
fi

mkdir -p "$ROOT/upstream"
echo "[GitSpace] Cloning GitComet at $COMMIT..."
git clone --filter=blob:none --no-checkout https://github.com/Auto-Explore/GitComet.git "$UPSTREAM_DIR"
git -C "$UPSTREAM_DIR" checkout "$COMMIT"

echo "[GitSpace] Applying GitSpace upstream patch..."
git -C "$UPSTREAM_DIR" apply "$PATCH"
echo "[GitSpace] Upstream GitComet ready! Run ./scripts/build-desktop.sh debug to build."
