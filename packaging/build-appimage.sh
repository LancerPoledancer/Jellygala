#!/usr/bin/env bash
# Builds a lean AppImage that bundles the Jellygala binary.
# GTK4 and GStreamer (plus their plugins) are expected on the host system.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

OUT_DIR="$ROOT/dist"
OUTPUT="$OUT_DIR/Jellygala-x86_64.AppImage"
APPDIR="$ROOT/target/appimage/AppDir"
TOOLS_DIR="$ROOT/target/appimage/tools"

mkdir -p "$TOOLS_DIR" "$OUT_DIR"

if [[ -n "${APPIMAGETOOL:-}" ]]; then
  TOOL="$APPIMAGETOOL"
elif command -v appimagetool >/dev/null 2>&1; then
  TOOL="$(command -v appimagetool)"
else
  TOOL="$TOOLS_DIR/appimagetool-x86_64.AppImage"
  if [[ ! -x "$TOOL" ]]; then
    echo "Downloading appimagetool..."
    curl -fsSL -o "$TOOL" \
      "https://github.com/AppImage/appimagetool/releases/download/continuous/appimagetool-x86_64.AppImage"
    chmod +x "$TOOL"
  fi
fi

echo "Building release binary..."
cargo build --release

rm -rf "$APPDIR"
mkdir -p \
  "$APPDIR/usr/bin" \
  "$APPDIR/usr/share/applications" \
  "$APPDIR/usr/share/icons/hicolor/256x256/apps"

install -m 755 target/release/jellygala "$APPDIR/usr/bin/jellygala"
install -m 644 packaging/jellygala.desktop "$APPDIR/usr/share/applications/jellygala.desktop"
install -m 644 packaging/jellygala.png \
  "$APPDIR/usr/share/icons/hicolor/256x256/apps/jellygala.png"
install -m 755 packaging/AppRun "$APPDIR/AppRun"

# appimagetool looks for the desktop file and icon at the AppDir root as well.
cp "$APPDIR/usr/share/applications/jellygala.desktop" "$APPDIR/jellygala.desktop"
cp "$APPDIR/usr/share/icons/hicolor/256x256/apps/jellygala.png" "$APPDIR/jellygala.png"

export ARCH=x86_64
if [[ ! -e /dev/fuse ]]; then
  export APPIMAGE_EXTRACT_AND_RUN=1
fi

TMP_OUTPUT="$OUTPUT.tmp"
"$TOOL" --no-appstream "$APPDIR" "$TMP_OUTPUT"
mv -f "$TMP_OUTPUT" "$OUTPUT"
echo "Built $OUTPUT"
