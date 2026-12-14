#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
PROFILE="${1:-debug}"
BIN="$ROOT/upstream/gitcomet/target/$PROFILE/gitspace"
ICNS="$ROOT/crates/gitspace-ext/assets/brand/GitSpace.icns"
APP_OUT="$ROOT/dist/GitSpace.app"

if [ ! -x "$BIN" ]; then
  echo "[GitSpace] Binary not found at $BIN — building ($PROFILE)..."
  "$ROOT/scripts/build-desktop.sh" "$PROFILE"
fi

rm -rf "$APP_OUT"
mkdir -p "$APP_OUT/Contents/MacOS" "$APP_OUT/Contents/Resources"
cp "$BIN" "$APP_OUT/Contents/MacOS/gitspace"
cp "$ICNS" "$APP_OUT/Contents/Resources/GitSpace.icns"

MCP_BIN=""
if [ -x "$ROOT/target/release/gitspace-mcp" ]; then
  MCP_BIN="$ROOT/target/release/gitspace-mcp"
elif [ -x "$ROOT/target/debug/gitspace-mcp" ]; then
  MCP_BIN="$ROOT/target/debug/gitspace-mcp"
fi
if [ -n "$MCP_BIN" ]; then
  cp "$MCP_BIN" "$APP_OUT/Contents/MacOS/gitspace-mcp"
  # Remove first so macOS Apple Silicon never reuses a cached vnode CS signature on an overwritten inode (SIGKILL 137).
  rm -f "$ROOT/dist/gitspace-mcp"
  cp "$MCP_BIN" "$ROOT/dist/gitspace-mcp"
  codesign --force --sign - "$ROOT/dist/gitspace-mcp"
fi

cat > "$APP_OUT/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "https://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>zh_CN</string>
  <key>CFBundleDisplayName</key>
  <string>GitSpace</string>
  <key>CFBundleExecutable</key>
  <string>gitspace</string>
  <key>CFBundleIdentifier</key>
  <string>local.gitspace.desktop</string>
  <key>CFBundleIconFile</key>
  <string>GitSpace.icns</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>GitSpace</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>0.1.0</string>
  <key>CFBundleVersion</key>
  <string>0.1.0</string>
  <key>LSMinimumSystemVersion</key>
  <string>13.0</string>
  <key>NSHighResolutionCapable</key>
  <true/>
</dict>
</plist>
PLIST

codesign --force --sign - "$APP_OUT"
touch "$APP_OUT"
echo "[GitSpace] Packaged macOS app bundle: $APP_OUT"
