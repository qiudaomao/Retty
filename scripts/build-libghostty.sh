#!/bin/bash
# Build libghostty-vt for macOS at the Ghostty commit Rex uses (native/GHOSTTY_COMMIT).
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
COMMIT=$(tr -d '[:space:]' < "$ROOT/native/GHOSTTY_COMMIT")
WORK=${WORK:-$ROOT/target/libghostty-build}
ARCH=$(uname -m)
OUT_DIR="$ROOT/native/macos-$([ "$ARCH" = "arm64" ] && echo arm64 || echo x86_64)"

mkdir -p "$WORK" "$OUT_DIR"
if [ ! -d "$WORK/ghostty/.git" ]; then
  git clone --filter=blob:none --no-checkout -q https://github.com/ghostty-org/ghostty.git "$WORK/ghostty"
fi
git -C "$WORK/ghostty" fetch -q origin "$COMMIT" 2>/dev/null || true
git -C "$WORK/ghostty" checkout -q "$COMMIT"

(cd "$WORK/ghostty" && zig build -Demit-lib-vt=true -Demit-xcframework=false -Doptimize=ReleaseFast -Dcpu=baseline --prefix "$WORK/out")

clang -dynamiclib -O2 \
  -Wl,-all_load "$WORK/out/lib/libghostty-vt.a" \
  -install_name @rpath/libghostty_vt.dylib \
  -o "$OUT_DIR/libghostty_vt.dylib"
strip -x "$OUT_DIR/libghostty_vt.dylib"
codesign --force --sign - "$OUT_DIR/libghostty_vt.dylib"
ls -lh "$OUT_DIR/libghostty_vt.dylib"
