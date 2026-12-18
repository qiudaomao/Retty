#!/bin/bash
# Build and package Retty.app for macOS with the Retty.icns app icon and libghostty_vt.dylib.
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
ARCH=$(uname -m)
LIB_DIR="$ROOT/native/macos-$([ "$ARCH" = "arm64" ] && echo arm64 || echo x86_64)"
APP_DIR="$ROOT/target/release/Retty.app"
VERSION=$(grep -m1 '^version' "$ROOT/Cargo.toml" | sed -E 's/.*"([^"]+)".*/\1/')

cargo build --release --manifest-path "$ROOT/Cargo.toml"

rm -rf "$APP_DIR"
mkdir -p "$APP_DIR/Contents/MacOS" "$APP_DIR/Contents/Resources" "$APP_DIR/Contents/Frameworks"

cp "$ROOT/target/release/Retty" "$APP_DIR/Contents/MacOS/Retty"
cp "$ROOT/assets/Retty.icns" "$APP_DIR/Contents/Resources/Retty.icns"
cp "$LIB_DIR/libghostty_vt.dylib" "$APP_DIR/Contents/Frameworks/libghostty_vt.dylib"

cat > "$APP_DIR/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>en</string>
  <key>CFBundleDisplayName</key>
  <string>Retty</string>
  <key>CFBundleExecutable</key>
  <string>Retty</string>
  <key>CFBundleIconFile</key>
  <string>Retty</string>
  <key>CFBundleIdentifier</key>
  <string>com.retty.app</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>Retty</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>${VERSION}</string>
  <key>CFBundleVersion</key>
  <string>1</string>
  <key>LSMinimumSystemVersion</key>
  <string>13.0</string>
  <key>NSHighResolutionCapable</key>
  <true/>
</dict>
</plist>
PLIST

SIGN_IDENTITY="${MACOS_SIGN_IDENTITY:-}"
if [ -z "$SIGN_IDENTITY" ]; then
  SIGN_IDENTITY=$(security find-identity -v -p codesigning 2>/dev/null \
    | sed -n 's/.*"\(Developer ID Application:[^"]*\)".*/\1/p' \
    | head -n1 || true)
fi

if [ -n "$SIGN_IDENTITY" ]; then
  echo "Signing with Developer ID: $SIGN_IDENTITY (Hardened Runtime + timestamp)"
  codesign --force --options runtime --timestamp --sign "$SIGN_IDENTITY" \
    "$APP_DIR/Contents/Frameworks/libghostty_vt.dylib"
  codesign --force --options runtime --timestamp --sign "$SIGN_IDENTITY" \
    "$APP_DIR/Contents/MacOS/Retty"
  codesign --force --options runtime --timestamp --sign "$SIGN_IDENTITY" \
    "$APP_DIR"
  codesign --verify --deep --strict --verbose=2 "$APP_DIR"
else
  echo "No Developer ID Application certificate found; falling back to ad-hoc signing"
  codesign --force --deep --sign - "$APP_DIR"
fi
echo "Bundled $APP_DIR"
