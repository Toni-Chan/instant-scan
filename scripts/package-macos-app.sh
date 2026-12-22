#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
ICON_SRC="$ROOT/desktop/src-tauri/icons/icon.png"
DIST_DIR="$ROOT/dist"
APP_NAME="Instant Scan.app"
APP_BUNDLE="$DIST_DIR/$APP_NAME"
RELEASE_BIN="$ROOT/desktop/src-tauri/target/release/instant-scan-desktop"

INSTALL=0
if [[ "${1:-}" == "--install" ]]; then
  INSTALL=1
fi

echo "==> Building release binary (offline)..."
cargo build --release --offline --manifest-path "$ROOT/desktop/src-tauri/Cargo.toml"

if [[ ! -f "$RELEASE_BIN" ]]; then
  echo "error: release binary not found at $RELEASE_BIN" >&2
  exit 1
fi

echo "==> Generating AppIcon.icns..."
WORK_DIR="$(mktemp -d)"
trap 'rm -rf "$WORK_DIR"' EXIT
ICONSET="$WORK_DIR/AppIcon.iconset"
mkdir -p "$ICONSET"

for sz in 16 32 128 256 512; do
  sips -s format png -z "$sz" "$sz" "$ICON_SRC" --out "$ICONSET/icon_${sz}x${sz}.png" >/dev/null
  sz2=$((sz * 2))
  sips -s format png -z "$sz2" "$sz2" "$ICON_SRC" --out "$ICONSET/icon_${sz}x${sz}@2x.png" >/dev/null
done
if ! iconutil -c icns "$ICONSET" -o "$WORK_DIR/AppIcon.icns" 2>/dev/null; then
  echo "==> iconutil unavailable, packing ICNS directly from PNG iconset..."
  python3 - "$ICONSET" "$WORK_DIR/AppIcon.icns" <<'PY'
import os, struct, sys

iconset, out_path = sys.argv[1], sys.argv[2]
entries = [
    (b"icp4", "icon_16x16.png"),
    (b"ic11", "icon_16x16@2x.png"),
    (b"icp5", "icon_32x32.png"),
    (b"ic12", "icon_32x32@2x.png"),
    (b"ic07", "icon_128x128.png"),
    (b"ic13", "icon_128x128@2x.png"),
    (b"ic08", "icon_256x256.png"),
    (b"ic14", "icon_256x256@2x.png"),
    (b"ic09", "icon_512x512.png"),
    (b"ic10", "icon_512x512@2x.png"),
]
body = bytearray()
for ostype, fname in entries:
    data = open(os.path.join(iconset, fname), "rb").read()
    body += ostype + struct.pack(">I", len(data) + 8) + data
with open(out_path, "wb") as f:
    f.write(b"icns" + struct.pack(">I", len(body) + 8) + body)
PY
fi

echo "==> Assembling $APP_BUNDLE..."
rm -rf "$APP_BUNDLE"
mkdir -p "$APP_BUNDLE/Contents/MacOS" "$APP_BUNDLE/Contents/Resources"

cp "$RELEASE_BIN" "$APP_BUNDLE/Contents/MacOS/Instant Scan"
chmod +x "$APP_BUNDLE/Contents/MacOS/Instant Scan"
cp "$WORK_DIR/AppIcon.icns" "$APP_BUNDLE/Contents/Resources/AppIcon.icns"

cat > "$APP_BUNDLE/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key>
  <string>Instant Scan</string>
  <key>CFBundleDisplayName</key>
  <string>Instant Scan</string>
  <key>CFBundleIdentifier</key>
  <string>io.instantscan.desktop</string>
  <key>CFBundleVersion</key>
  <string>0.2.0</string>
  <key>CFBundleShortVersionString</key>
  <string>0.2.0</string>
  <key>CFBundleExecutable</key>
  <string>Instant Scan</string>
  <key>CFBundleIconFile</key>
  <string>AppIcon</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>LSMinimumSystemVersion</key>
  <string>11.0</string>
  <key>LSApplicationCategoryType</key>
  <string>public.app-category.photography</string>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>NSSupportsAutomaticGraphicsSwitching</key>
  <true/>
</dict>
</plist>
PLIST

echo "==> Ad-hoc signing $APP_BUNDLE..."
# Note: intentionally no --options runtime so macOS allows loading Epson's Interpreter *.bundle dynamically.
codesign --force --deep --sign - "$APP_BUNDLE"
codesign --verify --deep --strict "$APP_BUNDLE"

echo "==> Built: $APP_BUNDLE"

if [[ "$INSTALL" -eq 1 ]]; then
  DEST="/Applications/$APP_NAME"
  if [[ ! -w "/Applications" ]]; then
    mkdir -p "$HOME/Applications"
    DEST="$HOME/Applications/$APP_NAME"
  fi
  echo "==> Installing to $DEST..."
  rm -rf "$DEST"
  ditto "$APP_BUNDLE" "$DEST"
  codesign --verify --deep --strict "$DEST"
  echo "==> Installed: $DEST"
fi
