#!/bin/bash
# Install Retty binary, icon, and XDG desktop entry for the current Linux user.
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
BIN_SRC="${1:-$ROOT/target/release/Retty}"
BIN_DIR="$HOME/.local/bin"
ICON_DIR="$HOME/.local/share/icons/hicolor/512x512/apps"
APP_DIR="$HOME/.local/share/applications"

mkdir -p "$BIN_DIR" "$ICON_DIR" "$APP_DIR"
install -m 755 "$BIN_SRC" "$BIN_DIR/Retty"
if [ -f "$(dirname "$BIN_SRC")/libghostty_vt.so" ]; then
  install -m 755 "$(dirname "$BIN_SRC")/libghostty_vt.so" "$BIN_DIR/libghostty_vt.so"
fi
install -m 644 "$ROOT/assets/icon.png" "$ICON_DIR/com.retty.app.png"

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

update-desktop-database "$APP_DIR" 2>/dev/null || true
echo "Installed Retty to $BIN_DIR/Retty and $APP_DIR/com.retty.app.desktop"
