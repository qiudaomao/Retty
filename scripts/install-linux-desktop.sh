#!/bin/bash
# Install Retty binary, icon, and XDG desktop entry for the current Linux user.
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
BIN_SRC="${1:-$ROOT/target/release/Retty}"
BIN_DIR="$HOME/.local/bin"
DATA_HOME="${XDG_DATA_HOME:-$HOME/.local/share}"
HICOLOR_DIR="$DATA_HOME/icons/hicolor"
APP_DIR="$DATA_HOME/applications"

mkdir -p "$BIN_DIR" "$APP_DIR"
install -m 755 "$BIN_SRC" "$BIN_DIR/Retty"
if [ -f "$(dirname "$BIN_SRC")/libghostty_vt.so" ]; then
  install -m 755 "$(dirname "$BIN_SRC")/libghostty_vt.so" "$BIN_DIR/libghostty_vt.so"
fi

resize_icon() {
  local src="$1" size="$2" dst="$3"
  if command -v magick >/dev/null 2>&1; then
    magick "$src" -resize "${size}x${size}" "$dst"
  elif command -v convert >/dev/null 2>&1; then
    convert "$src" -resize "${size}x${size}" "$dst"
  elif command -v python3 >/dev/null 2>&1 && python3 -c "import PIL.Image" >/dev/null 2>&1; then
    python3 -c 'import sys; from PIL import Image; Image.open(sys.argv[1]).resize((int(sys.argv[2]), int(sys.argv[2])), Image.LANCZOS).save(sys.argv[3])' "$src" "$size" "$dst"
  else
    return 1
  fi
}

# Install a properly sized 512x512 icon into hicolor/512x512/apps (never a mismatched 1024x1024 PNG).
if [ -f "$ROOT/assets/icon-512.png" ]; then
  mkdir -p "$HICOLOR_DIR/512x512/apps"
  install -m 644 "$ROOT/assets/icon-512.png" "$HICOLOR_DIR/512x512/apps/com.retty.app.png"
elif mkdir -p "$HICOLOR_DIR/512x512/apps" && resize_icon "$ROOT/assets/icon.png" 512 "$HICOLOR_DIR/512x512/apps/com.retty.app.png"; then
  chmod 644 "$HICOLOR_DIR/512x512/apps/com.retty.app.png"
else
  # Fallback to matching 1024x1024 directory if no pre-sized icon or resizer is available.
  mkdir -p "$HICOLOR_DIR/1024x1024/apps"
  install -m 644 "$ROOT/assets/icon.png" "$HICOLOR_DIR/1024x1024/apps/com.retty.app.png"
fi

# Also populate smaller hicolor sizes when an image resizer is available.
for size in 256 128; do
  mkdir -p "$HICOLOR_DIR/${size}x${size}/apps"
  if resize_icon "$ROOT/assets/icon.png" "$size" "$HICOLOR_DIR/${size}x${size}/apps/com.retty.app.png" 2>/dev/null; then
    chmod 644 "$HICOLOR_DIR/${size}x${size}/apps/com.retty.app.png"
  else
    rmdir "$HICOLOR_DIR/${size}x${size}/apps" 2>/dev/null || true
    rmdir "$HICOLOR_DIR/${size}x${size}" 2>/dev/null || true
  fi
done

cat > "$APP_DIR/com.retty.app.desktop" <<DESKTOP
[Desktop Entry]
Type=Application
Name=Retty
Comment=Cross-platform GPUI + libghostty-vt Rex & herdr-core terminal client
Exec=$BIN_DIR/Retty
Icon=com.retty.app
Terminal=false
Categories=System;TerminalEmulator;Development;
StartupWMClass=com.retty.app
DESKTOP

# Refresh the GTK/XDG icon cache so launchers immediately pick up the installed icon.
if [ ! -f "$HICOLOR_DIR/index.theme" ] && [ -f /usr/share/icons/hicolor/index.theme ]; then
  install -m 644 /usr/share/icons/hicolor/index.theme "$HICOLOR_DIR/index.theme"
fi
for cache_cmd in gtk-update-icon-cache gtk-update-icon-cache-3.0 gtk4-update-icon-cache; do
  if command -v "$cache_cmd" >/dev/null 2>&1; then
    "$cache_cmd" -f -t "$HICOLOR_DIR" 2>/dev/null || true
    break
  fi
done

update-desktop-database "$APP_DIR" 2>/dev/null || true
echo "Installed Retty to $BIN_DIR/Retty and $APP_DIR/com.retty.app.desktop"
