#!/usr/bin/env bash
set -euo pipefail

VERSION="${1:?Usage: package_linux_deb.sh <version> <binary_path> [out_dir] [arch]}"
BIN_PATH="${2:?Usage: package_linux_deb.sh <version> <binary_path> [out_dir] [arch]}"
OUT_DIR="${3:-dist}"
ARCH="${4:-amd64}"

if [ ! -f "$BIN_PATH" ]; then
  echo "Binary not found: $BIN_PATH" >&2
  exit 1
fi

mkdir -p "$OUT_DIR"
STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT

# Debian version strings use '~' for prerelease ordering (e.g. 0.2.0-beta.1 -> 0.2.0~beta.1)
DEB_VERSION="${VERSION//-/\~}"

PKG="$STAGE/nyanotepad"
mkdir -p \
  "$PKG/DEBIAN" \
  "$PKG/usr/bin" \
  "$PKG/usr/share/applications" \
  "$PKG/usr/share/doc/nyanotepad" \
  "$PKG/usr/share/icons/hicolor/512x512/apps" \
  "$PKG/usr/share/icons/hicolor/scalable/apps"

cp "$BIN_PATH" "$PKG/usr/bin/nyanotepad"
chmod 0755 "$PKG/usr/bin/nyanotepad"

if [ -f "README.md" ]; then
  cp "README.md" "$PKG/usr/share/doc/nyanotepad/README.md"
fi
if [ -f "packaging/icons/icon.png" ]; then
  cp "packaging/icons/icon.png" "$PKG/usr/share/icons/hicolor/512x512/apps/nyanotepad.png"
fi
if [ -f "packaging/icons/icon.svg" ]; then
  cp "packaging/icons/icon.svg" "$PKG/usr/share/icons/hicolor/scalable/apps/nyanotepad.svg"
fi

cat > "$PKG/usr/share/applications/nyanotepad.desktop" <<'EOF'
[Desktop Entry]
Name=NyaNotepad
Comment=Lightweight high-performance text editor for huge files
Exec=/usr/bin/nyanotepad %F
Icon=nyanotepad
Terminal=false
Type=Application
Categories=Utility;TextEditor;Development;
MimeType=text/plain;text/markdown;application/json;
StartupNotify=true
EOF

INSTALLED_SIZE="$(du -sk "$PKG/usr" | awk '{print $1}')"

cat > "$PKG/DEBIAN/control" <<EOF
Package: nyanotepad
Version: ${DEB_VERSION}
Section: editors
Priority: optional
Architecture: ${ARCH}
Installed-Size: ${INSTALLED_SIZE}
Maintainer: stevennight <https://github.com/NyaToriStudio/NyaNotepad>
Homepage: https://github.com/NyaToriStudio/NyaNotepad
Description: Lightweight cross-platform text editor for huge files
 NyaNotepad is a native Rust (Iced) desktop text editor designed for
 instant opening of multi-hundred-MB and GB files with bounded memory,
 incremental WAL crash recovery, and lossless encoding preservation.
EOF

DEB_PATH="$OUT_DIR/NyaNotepad_${VERSION}_${ARCH}.deb"
rm -f "$DEB_PATH"
dpkg-deb --root-owner-group --build "$PKG" "$DEB_PATH"
ls -lh "$DEB_PATH"
