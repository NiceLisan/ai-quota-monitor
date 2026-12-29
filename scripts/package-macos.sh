#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO_ROOT"

VERSION="${1:-}"
if [[ -z "$VERSION" ]]; then
  VERSION="$(node -p "require('./package.json').version")"
fi

APP_PATH="$REPO_ROOT/target/universal-apple-darwin/release/bundle/macos/AI Quota Monitor.app"
BIN_PATH="$APP_PATH/Contents/MacOS/ai-quota-monitor"
if [[ ! -d "$APP_PATH" ]]; then
  echo "ERROR: macOS app bundle not found: $APP_PATH" >&2
  exit 1
fi
if [[ ! -f "$BIN_PATH" ]]; then
  echo "ERROR: macOS binary not found: $BIN_PATH" >&2
  exit 1
fi

ARCHS="$(lipo -archs "$BIN_PATH")"
echo "Verified universal binary architectures: $ARCHS"
if [[ "$ARCHS" != *"arm64"* || "$ARCHS" != *"x86_64"* ]]; then
  echo "ERROR: Expected both arm64 and x86_64 in universal binary, got: $ARCHS" >&2
  exit 1
fi

OUT_DIR="$REPO_ROOT/dist-artifacts-macos"
DMG_STAGE="$REPO_ROOT/dmg-staging"
rm -rf "$OUT_DIR" "$DMG_STAGE"
mkdir -p "$OUT_DIR" "$DMG_STAGE"

# Stage .app + /Applications symlink (avoids headless Finder AppleScript failures in CI)
cp -R "$APP_PATH" "$DMG_STAGE/"
ln -s /Applications "$DMG_STAGE/Applications"

DMG_NAME="AIQuotaMonitor_${VERSION}_universal.dmg"
ZIP_NAME="AIQuotaMonitor_${VERSION}_universal.app.zip"

hdiutil create \
  -volname "AI Quota Monitor" \
  -srcfolder "$DMG_STAGE" \
  -ov \
  -format UDZO \
  "$OUT_DIR/$DMG_NAME"

ditto -c -k --sequesterRsrc --keepParent "$APP_PATH" "$OUT_DIR/$ZIP_NAME"

(
  cd "$OUT_DIR"
  shasum -a 256 "$DMG_NAME" "$ZIP_NAME" > SHA256SUMS-macos.txt
)

rm -rf "$DMG_STAGE"

echo "=== Packaged macOS artifacts in $OUT_DIR ==="
ls -lh "$OUT_DIR"
