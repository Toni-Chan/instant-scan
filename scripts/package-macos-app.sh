#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
ICON_SRC="$ROOT/desktop/src-tauri/icons/icon.png"
DIST_DIR="$ROOT/dist"
APP_NAME="Instant Scan.app"

HOST_ARCH="$(uname -m)"
if [[ "$HOST_ARCH" == "arm64" ]]; then
  NATIVE_ARCH="arm64"
else
  NATIVE_ARCH="x64"
fi

ARCH="native"
INSTALL=0
MAKE_ZIP=0

while [[ $# -gt 0 ]]; do
  case "$1" in
    --install)
      INSTALL=1
      shift
      ;;
    --zip)
      MAKE_ZIP=1
      shift
      ;;
    --arch)
      if [[ $# -lt 2 ]]; then
        echo "error: --arch requires a value (arm64 | x64 | native)" >&2
        exit 2
      fi
      ARCH="$2"
      shift 2
      ;;
    --arch=*)
      ARCH="${1#--arch=}"
      shift
      ;;
    -h|--help)
      echo "Usage: $0 [--arch arm64|x64|native] [--zip] [--install]"
      exit 0
      ;;
    *)
      echo "error: unknown option: $1" >&2
      exit 2
      ;;
  esac
done

if [[ "$ARCH" == "native" ]]; then
  ARCH="$NATIVE_ARCH"
fi

case "$ARCH" in
  arm64|aarch64)
    ARCH="arm64"
    RUST_TARGET="aarch64-apple-darwin"
    ;;
  x64|x86_64)
    ARCH="x64"
    RUST_TARGET="x86_64-apple-darwin"
    ;;
  *)
    echo "error: unsupported --arch '$ARCH' (expected arm64, x64, or native)" >&2
    exit 2
    ;;
esac

VERSION="$(sed -nE 's/^version = "([^"]+)"/\1/p' "$ROOT/Cargo.toml" | head -n 1)"
VERSION="${VERSION:-0.4.0}"

export MACOSX_DEPLOYMENT_TARGET=11.0

DESKTOP_BIN="$ROOT/desktop/src-tauri/target/$RUST_TARGET/release/instant-scan-desktop"
CLI_BIN="$ROOT/target/$RUST_TARGET/release/instant-scan"
PROBE_BIN="$ROOT/target/$RUST_TARGET/release/v600-probe"

echo "==> Building Instant Scan v$VERSION ($ARCH / $RUST_TARGET, offline)..."
cargo build --release --offline --target "$RUST_TARGET" \
  --manifest-path "$ROOT/desktop/src-tauri/Cargo.toml"

if [[ ! -f "$DESKTOP_BIN" ]]; then
  echo "error: release binary not found at $DESKTOP_BIN" >&2
  exit 1
fi

if [[ "$MAKE_ZIP" -eq 1 ]]; then
  echo "==> Building CLI binaries ($ARCH / $RUST_TARGET, offline)..."
  cargo build --release --offline --target "$RUST_TARGET" \
    --manifest-path "$ROOT/Cargo.toml" --bin instant-scan --bin v600-probe
  for req in "$CLI_BIN" "$PROBE_BIN"; do
    if [[ ! -f "$req" ]]; then
      echo "error: CLI binary not found at $req" >&2
      exit 1
    fi
  done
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

assemble_and_sign_app() {
  local target_bundle="$1"
  echo "==> Assembling $target_bundle..."
  rm -rf "$target_bundle"
  mkdir -p "$target_bundle/Contents/MacOS" "$target_bundle/Contents/Resources"

  cp "$DESKTOP_BIN" "$target_bundle/Contents/MacOS/Instant Scan"
  chmod +x "$target_bundle/Contents/MacOS/Instant Scan"
  cp "$WORK_DIR/AppIcon.icns" "$target_bundle/Contents/Resources/AppIcon.icns"

  cat > "$target_bundle/Contents/Info.plist" <<PLIST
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
  <string>${VERSION}</string>
  <key>CFBundleShortVersionString</key>
  <string>${VERSION}</string>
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

  echo "==> Ad-hoc signing $target_bundle..."
  # Note: intentionally no --options runtime so macOS allows loading Epson's Interpreter *.bundle dynamically.
  codesign --force --deep --sign - "$target_bundle"
  codesign --verify --deep --strict "$target_bundle"
}

NATIVE_BUNDLE="$DIST_DIR/$APP_NAME"
BUILT_BUNDLE="$NATIVE_BUNDLE"

if [[ "$MAKE_ZIP" -eq 1 ]]; then
  PKG_NAME="InstantScan-v${VERSION}-macos-${ARCH}"
  PKG_DIR="$DIST_DIR/$PKG_NAME"
  ZIP_PATH="$DIST_DIR/${PKG_NAME}.zip"

  rm -rf "$PKG_DIR"
  mkdir -p "$PKG_DIR"
  assemble_and_sign_app "$PKG_DIR/$APP_NAME"
  BUILT_BUNDLE="$PKG_DIR/$APP_NAME"

  cp "$CLI_BIN" "$PKG_DIR/instant-scan"
  cp "$PROBE_BIN" "$PKG_DIR/v600-probe"
  chmod +x "$PKG_DIR/instant-scan" "$PKG_DIR/v600-probe"
  cp "$ROOT/README.md" "$PKG_DIR/README.md"

  echo "==> Creating release archive $ZIP_PATH..."
  rm -f "$ZIP_PATH"
  ditto -c -k --sequesterRsrc --keepParent "$PKG_DIR" "$ZIP_PATH"
  echo "==> Built archive: $ZIP_PATH"

  if [[ "$ARCH" == "$NATIVE_ARCH" ]]; then
    rm -rf "$NATIVE_BUNDLE"
    ditto "$PKG_DIR/$APP_NAME" "$NATIVE_BUNDLE"
    codesign --verify --deep --strict "$NATIVE_BUNDLE"
    BUILT_BUNDLE="$NATIVE_BUNDLE"
  fi
else
  assemble_and_sign_app "$NATIVE_BUNDLE"
fi

echo "==> Built: $BUILT_BUNDLE"

if [[ "$INSTALL" -eq 1 ]]; then
  if [[ "$ARCH" != "$NATIVE_ARCH" && "$HOST_ARCH" != "arm64" ]]; then
    echo "error: cannot install $ARCH app natively on $HOST_ARCH host" >&2
    exit 1
  fi
  DEST="/Applications/$APP_NAME"
  if [[ ! -w "/Applications" ]]; then
    mkdir -p "$HOME/Applications"
    DEST="$HOME/Applications/$APP_NAME"
  fi
  echo "==> Installing to $DEST..."
  rm -rf "$DEST"
  ditto "$BUILT_BUNDLE" "$DEST"
  codesign --verify --deep --strict "$DEST"
  echo "==> Installed: $DEST"
fi
