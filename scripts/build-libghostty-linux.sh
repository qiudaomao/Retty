#!/bin/bash
# Build libghostty-vt for Linux (x86_64 / aarch64) at the pinned native/GHOSTTY_COMMIT.
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
COMMIT=$(tr -d '[:space:]' < "$ROOT/native/GHOSTTY_COMMIT")
WORK=${WORK:-${TMPDIR:-/tmp}/retty-libghostty-build}
ARCH=$(uname -m)
OUT_DIR="$ROOT/native/linux-$([ "$ARCH" = "aarch64" ] && echo arm64 || echo x86_64)"

mkdir -p "$WORK" "$OUT_DIR"
if [ -d "$WORK/ghostty/.git" ]; then
  if ! git -C "$WORK/ghostty" cat-file -e "${COMMIT}^{tree}" 2>/dev/null; then
    git -C "$WORK/ghostty" fetch --depth=1 origin "$COMMIT" || rm -rf "$WORK/ghostty"
  fi
fi
if [ ! -d "$WORK/ghostty/.git" ]; then
  rm -rf "$WORK/ghostty"
  mkdir -p "$WORK/ghostty"
  git -C "$WORK/ghostty" init -q
  git -C "$WORK/ghostty" remote add origin https://github.com/ghostty-org/ghostty.git
  git -C "$WORK/ghostty" fetch --depth=1 origin "$COMMIT"
fi
git -C "$WORK/ghostty" checkout -f -q "$COMMIT"

(cd "$WORK/ghostty" && zig build -Demit-lib-vt=true -Demit-xcframework=false -Doptimize=ReleaseFast -Dcpu=baseline --prefix "$WORK/out")

cp "$WORK/out/lib/libghostty-vt.a" "$OUT_DIR/libghostty_vt.a"
ls -lh "$OUT_DIR/libghostty_vt.a"
