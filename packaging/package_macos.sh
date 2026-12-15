#!/usr/bin/env bash
set -euo pipefail

VERSION="${1:?Usage: package_macos.sh <version> <binary_path> [out_dir]}"
BIN_PATH="${2:?Usage: package_macos.sh <version> <binary_path> [out_dir]}"
OUT_DIR="${3:-dist}"

if [ ! -f "$BIN_PATH" ]; then
  echo "Binary not found: $BIN_PATH" >&2
  exit 1
fi

mkdir -p "$OUT_DIR"
STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT

APP="$STAGE/NyaNotepad.app"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN_PATH" "$APP/Contents/MacOS/nyanotepad"
chmod +x "$APP/Contents/MacOS/nyanotepad"

sed "s/__VERSION__/${VERSION}/g" packaging/Info.plist.in > "$APP/Contents/Info.plist"

# Ad-hoc sign the .app bundle and strictly verify the signature
codesign --force --deep --sign - "$APP"
codesign --verify --deep --strict --verbose=2 "$APP"

ln -s /Applications "$STAGE/Applications"
DMG_PATH="$OUT_DIR/NyaNotepad_${VERSION}_macos_arm64.dmg"
rm -f "$DMG_PATH"
hdiutil create \
  -volname "NyaNotepad" \
  -srcfolder "$STAGE" \
  -ov -format UDZO \
  "$DMG_PATH"

ls -lh "$DMG_PATH"
