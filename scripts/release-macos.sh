#!/usr/bin/env bash
# Build, Developer-ID sign, Apple-notarize, staple, package, and upload Retty-macos-arm64.tar.gz
# to the GitHub Release for the current Cargo.toml version (avoiding `xattr -dr com.apple.quarantine`).
#
# Usage:
#   scripts/release-macos.sh                  # Build, sign, notarize, staple, package, and upload to GitHub Release
#   scripts/release-macos.sh --no-upload      # Build, sign, notarize, staple, and package locally only
#   scripts/release-macos.sh --tag v0.1.10    # Override GitHub Release tag
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
APP_DIR="$ROOT/target/release/Retty.app"
DIST_DIR="$ROOT/dist"
ARCH="$(uname -m)"
ASSET_NAME="Retty-macos-${ARCH}.tar.gz"
ASSET_PATH="$DIST_DIR/$ASSET_NAME"
VERSION="$(grep -m1 '^version' "$ROOT/Cargo.toml" | sed -E 's/.*"([^"]+)".*/\1/')"
TAG="v${VERSION}"
DO_UPLOAD=1

while [ $# -gt 0 ]; do
  case "$1" in
    --no-upload) DO_UPLOAD=0 ;;
    --tag)       shift; TAG="${1:?missing tag}" ;;
    -h|--help)   sed -n '2,8p' "$0"; exit 0 ;;
    *)           echo "Unknown option: $1" >&2; exit 1 ;;
  esac
  shift
done

# Load App Store Connect API key credentials (shared with Retty-mobile TestFlight uploads).
ASC_CONFIG_FILE="${ASC_CONFIG_FILE:-$HOME/.appstoreconnect/config.env}"
if [ -f "$ASC_CONFIG_FILE" ]; then
  _ENV_ASC_KEY_ID="${ASC_KEY_ID:-}"
  _ENV_ASC_ISSUER_ID="${ASC_ISSUER_ID:-}"
  _ENV_ASC_KEY_PATH="${ASC_KEY_PATH:-}"
  # shellcheck disable=SC1090
  source "$ASC_CONFIG_FILE"
  [ -n "$_ENV_ASC_KEY_ID" ] && ASC_KEY_ID="$_ENV_ASC_KEY_ID"
  [ -n "$_ENV_ASC_ISSUER_ID" ] && ASC_ISSUER_ID="$_ENV_ASC_ISSUER_ID"
  [ -n "$_ENV_ASC_KEY_PATH" ] && ASC_KEY_PATH="$_ENV_ASC_KEY_PATH"
fi

echo "=== 1. Building & Developer-ID signing Retty.app ($TAG) ==="
"$ROOT/scripts/bundle-macos.sh"

# Ensure bundle is actually signed with a Developer ID cert before notarizing.
SIGN_INFO="$(codesign -dv --verbose=4 "$APP_DIR" 2>&1 || true)"
if ! printf '%s\n' "$SIGN_INFO" | grep -q "Authority=Developer ID Application:"; then
  echo "ERROR: $APP_DIR is not signed with a Developer ID Application certificate." >&2
  printf '%s\n' "$SIGN_INFO" >&2
  exit 1
fi

echo ""
echo "=== 2. Submitting Retty.app to Apple Notary ==="
NOTARY_ZIP="$DIST_DIR/Retty-notary-${ARCH}.zip"
mkdir -p "$DIST_DIR"
rm -f "$NOTARY_ZIP"
ditto -c -k --keepParent "$APP_DIR" "$NOTARY_ZIP"

NOTARY_AUTH=()
if [ -n "${NOTARY_KEYCHAIN_PROFILE:-}" ]; then
  NOTARY_AUTH=(--keychain-profile "$NOTARY_KEYCHAIN_PROFILE")
elif [ -n "${ASC_KEY_ID:-}" ] && [ -n "${ASC_ISSUER_ID:-}" ]; then
  ASC_KEY_PATH="${ASC_KEY_PATH:-$HOME/.appstoreconnect/private_keys/AuthKey_${ASC_KEY_ID}.p8}"
  if [ ! -f "$ASC_KEY_PATH" ]; then
    echo "App Store Connect API key not found at $ASC_KEY_PATH" >&2
    exit 1
  fi
  NOTARY_AUTH=(--key "$ASC_KEY_PATH" --key-id "$ASC_KEY_ID" --issuer "$ASC_ISSUER_ID")
else
  echo "ERROR: No notarization credentials found. Configure ~/.appstoreconnect/config.env or NOTARY_KEYCHAIN_PROFILE." >&2
  exit 1
fi

xcrun notarytool submit "$NOTARY_ZIP" "${NOTARY_AUTH[@]}" --wait
rm -f "$NOTARY_ZIP"

echo ""
echo "=== 3. Stapling & verifying Gatekeeper acceptance ==="
xcrun stapler staple "$APP_DIR"
xcrun stapler validate "$APP_DIR"
spctl --assess --type execute --verbose=4 "$APP_DIR"

echo ""
echo "=== 4. Packaging $ASSET_NAME ==="
rm -f "$ASSET_PATH"
COPYFILE_DISABLE=1 tar -czf "$ASSET_PATH" -C "$ROOT/target/release" Retty.app
MAC_SHA="$(shasum -a 256 "$ASSET_PATH" | awk '{print $1}')"
echo "$MAC_SHA  $ASSET_NAME"

if [ "$DO_UPLOAD" -eq 0 ]; then
  echo "Skipping GitHub upload (--no-upload)."
  exit 0
fi

echo ""
echo "=== 5. Uploading $ASSET_NAME & updating SHA256SUMS.txt on GitHub Release $TAG ==="
cd "$ROOT"
if ! gh release view "$TAG" >/dev/null 2>&1; then
  gh release create "$TAG" "$ASSET_PATH" \
    --target main \
    --title "Retty ${TAG}" \
    --generate-notes
else
  gh release upload "$TAG" "$ASSET_PATH" --clobber
fi

# Download existing SHA256SUMS.txt (if present), upsert macOS checksum, and re-upload.
SUMS_TMP="$DIST_DIR/SHA256SUMS.txt"
rm -f "$SUMS_TMP"
if gh release download "$TAG" -p "SHA256SUMS.txt" -D "$DIST_DIR" --clobber 2>/dev/null; then
  grep -vE "  ${ASSET_NAME}$" "$SUMS_TMP" > "${SUMS_TMP}.new" || true
  mv "${SUMS_TMP}.new" "$SUMS_TMP"
fi
echo "${MAC_SHA}  ${ASSET_NAME}" >> "$SUMS_TMP"
sort -k2 "$SUMS_TMP" -o "$SUMS_TMP"
cat "$SUMS_TMP"
gh release upload "$TAG" "$SUMS_TMP" --clobber
LATEST_JSON_TMP="$DIST_DIR/latest.json"
REPO_SLUG="$(gh repo view --json nameWithOwner -q .nameWithOwner 2>/dev/null || echo 'qiudaomao/Retty')"
if python3 "$ROOT/scripts/generate-latest-json.py" --repo "$REPO_SLUG" --tag "$TAG" --out "$LATEST_JSON_TMP"; then
  gh release upload "$TAG" "$LATEST_JSON_TMP" --clobber
fi
echo "Done: uploaded notarized $ASSET_NAME and latest.json to GitHub Release $TAG"
