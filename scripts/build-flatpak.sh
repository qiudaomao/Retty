#!/usr/bin/env bash
# Build a standalone Linux Flatpak bundle (`dist/Retty-linux-<arch>.flatpak`) for Retty.
#
# Usage:
#   ./scripts/build-flatpak.sh                      # Build release binary (if needed) + .flatpak bundle
#   ./scripts/build-flatpak.sh --binary PATH        # Package an existing Retty binary
#   ./scripts/build-flatpak.sh --install            # Also install into --user Flatpak after building
#   ./scripts/build-flatpak.sh --out PATH           # Custom output .flatpak bundle path
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
APP_ID="com.retty.app"
RUNTIME_VER="${FLATPAK_RUNTIME_VERSION:-25.08}"
ARCH="$(uname -m)"
if [ "$ARCH" = "aarch64" ]; then
  NORM_ARCH="arm64"
else
  NORM_ARCH="$ARCH"
fi
BINARY=""
OUT_BUNDLE=""
DO_INSTALL=0

while [ $# -gt 0 ]; do
  case "$1" in
    --binary)
      BINARY="$2"
      shift 2
      ;;
    --out)
      OUT_BUNDLE="$2"
      shift 2
      ;;
    --install)
      DO_INSTALL=1
      shift
      ;;
    -h|--help)
      sed -n '2,9p' "$0"
      exit 0
      ;;
    *)
      echo "Unknown option: $1" >&2
      exit 1
      ;;
  esac
done

for tool in flatpak flatpak-builder; do
  if ! command -v "$tool" >/dev/null 2>&1; then
    echo "ERROR: '$tool' is required. Install flatpak and flatpak-builder first." >&2
    exit 1
  fi
done

if [ -z "$BINARY" ]; then
  BINARY="$ROOT/target/release/Retty"
  if [ ! -f "$BINARY" ]; then
    echo "=== Building Retty release binary ==="
    if [ ! -f "$ROOT/native/linux-${NORM_ARCH}/libghostty-vt.a" ] && [ ! -f "$ROOT/native/linux-${NORM_ARCH}/libghostty_vt.a" ]; then
      "$ROOT/scripts/build-libghostty-linux.sh"
    fi
    (cd "$ROOT" && cargo build --release)
  fi
fi

if [ ! -f "$BINARY" ]; then
  echo "ERROR: Retty binary not found at $BINARY" >&2
  exit 1
fi

if [ -z "$OUT_BUNDLE" ]; then
  OUT_BUNDLE="$ROOT/dist/Retty-linux-${NORM_ARCH}.flatpak"
fi
mkdir -p "$(dirname "$OUT_BUNDLE")"

# Ensure Flathub remote and Freedesktop runtime/SDK are available for the user
flatpak remote-add --user --if-not-exists flathub https://dl.flathub.org/repo/flathub.flatpakrepo
if ! flatpak info --user "org.freedesktop.Platform//${RUNTIME_VER}" >/dev/null 2>&1 && \
   ! flatpak info --system "org.freedesktop.Platform//${RUNTIME_VER}" >/dev/null 2>&1; then
  echo "=== Installing org.freedesktop.Platform//${RUNTIME_VER} and Sdk//${RUNTIME_VER} ==="
  flatpak install --user -y --noninteractive flathub \
    "org.freedesktop.Platform//${RUNTIME_VER}" \
    "org.freedesktop.Sdk//${RUNTIME_VER}"
fi

WORK_DIR="$ROOT/target/flatpak-work"
STAGE_DIR="$WORK_DIR/stage"
BUILD_DIR="$WORK_DIR/build"
REPO_DIR="$WORK_DIR/repo"
rm -rf "$STAGE_DIR" "$BUILD_DIR" "$REPO_DIR"
mkdir -p "$STAGE_DIR/icons" "$STAGE_DIR/extra-libs"

cp "$BINARY" "$STAGE_DIR/Retty"
chmod 755 "$STAGE_DIR/Retty"
cp "$ROOT/packaging/flatpak/${APP_ID}.yml" "$STAGE_DIR/${APP_ID}.yml"
cp "$ROOT/packaging/flatpak/${APP_ID}.desktop" "$STAGE_DIR/${APP_ID}.desktop"
cp "$ROOT/packaging/flatpak/${APP_ID}.metainfo.xml" "$STAGE_DIR/${APP_ID}.metainfo.xml"

# Bundle sibling libghostty_vt.so if dynamically linked
BIN_DIR="$(dirname "$BINARY")"
if [ -f "$BIN_DIR/libghostty_vt.so" ]; then
  cp -aL "$BIN_DIR/libghostty_vt.so" "$STAGE_DIR/extra-libs/"
fi

# Generate 512, 256, and 128 hicolor icons
resize_icon() {
  local src="$1" size="$2" dst="$3"
  if command -v python3 >/dev/null 2>&1 && python3 -c "import PIL.Image" >/dev/null 2>&1; then
    python3 -c 'import sys; from PIL import Image; Image.open(sys.argv[1]).resize((int(sys.argv[2]), int(sys.argv[2])), Image.LANCZOS).save(sys.argv[3])' "$src" "$size" "$dst"
  elif command -v magick >/dev/null 2>&1; then
    magick "$src" -resize "${size}x${size}" "$dst"
  elif command -v convert >/dev/null 2>&1; then
    convert "$src" -resize "${size}x${size}" "$dst"
  else
    echo "ERROR: Need python3-pil or ImageMagick to resize icons" >&2
    exit 1
  fi
}

if [ -f "$ROOT/assets/icon-512.png" ]; then
  cp "$ROOT/assets/icon-512.png" "$STAGE_DIR/icons/icon-512.png"
else
  resize_icon "$ROOT/assets/icon.png" 512 "$STAGE_DIR/icons/icon-512.png"
fi
resize_icon "$ROOT/assets/icon.png" 256 "$STAGE_DIR/icons/icon-256.png"
resize_icon "$ROOT/assets/icon.png" 128 "$STAGE_DIR/icons/icon-128.png"

# Check which shared libraries needed by Retty are NOT already present in org.freedesktop.Platform
RUNTIME_FILES=$(flatpak info --show-location "org.freedesktop.Platform//${RUNTIME_VER}" 2>/dev/null || true)
if [ -n "$RUNTIME_FILES" ] && [ -d "$RUNTIME_FILES/files/lib" ]; then
  echo "=== Checking shared library compatibility against org.freedesktop.Platform//${RUNTIME_VER} ==="
  while IFS= read -r line; do
    soname=$(echo "$line" | awk '{print $1}')
    sopath=$(echo "$line" | awk '{print $3}')
    [ -n "$soname" ] && [ -n "$sopath" ] && [ -f "$sopath" ] || continue
    # Never bundle core glibc / dynamic linker / GPU driver libraries
    case "$soname" in
      linux-vdso.so.*|ld-linux*|libc.so.*|libm.so.*|libdl.so.*|libpthread.so.*|librt.so.*|libresolv.so.*|libgcc_s.so.*|libstdc++.so.*|libGL*.so.*|libEGL*.so.*|libvulkan.so.*|libdrm*.so.*)
        continue
        ;;
    esac
    if ! find "$RUNTIME_FILES/files/lib" "$RUNTIME_FILES/files/lib64" -name "$soname" 2>/dev/null | grep -q .; then
      echo "  Bundling non-runtime library: $soname ($sopath)"
      cp -L "$sopath" "$STAGE_DIR/extra-libs/$soname"
    fi
  done < <(ldd "$BINARY" | grep '=> /')
fi

# Validate AppStream metainfo if appstreamcli is installed
if command -v appstreamcli >/dev/null 2>&1; then
  echo "=== Validating AppStream metainfo ==="
  appstreamcli validate --no-net "$STAGE_DIR/${APP_ID}.metainfo.xml" || true
fi

echo "=== Building Flatpak with flatpak-builder ==="
flatpak-builder \
  --force-clean \
  --user \
  --disable-rofiles-fuse \
  --repo="$REPO_DIR" \
  "$BUILD_DIR" \
  "$STAGE_DIR/${APP_ID}.yml"

echo "=== Exporting single-file bundle: $OUT_BUNDLE ==="
flatpak build-bundle \
  "$REPO_DIR" \
  "$OUT_BUNDLE" \
  "$APP_ID" \
  --runtime-repo=https://dl.flathub.org/repo/flathub.flatpakrepo

ls -lh "$OUT_BUNDLE"

if [ "$DO_INSTALL" -eq 1 ]; then
  echo "=== Installing $OUT_BUNDLE (--user) ==="
  flatpak install --user -y --reinstall "$OUT_BUNDLE"
  echo "Installed! Launch with: flatpak run $APP_ID"
fi
