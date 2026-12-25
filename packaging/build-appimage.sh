#!/usr/bin/env bash
set -euo pipefail

# NOTE: This AppImage bundles only the Rust binary, the desktop file and
# the icons. System GTK4 libraries are NOT bundled, so the resulting image
# is not fully portable: it runs only on systems with a compatible GTK4
# stack installed. For a fully portable image, use linuxdeploy-plugin-gtk
# (not wired into this script). A bare binary alone is not portable.

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# rust/Cargo.toml is the single source of truth for the version.
VERSION="$(awk -F'"' '/^version = / { print $2; exit }' "$ROOT/rust/Cargo.toml")"
APPDIR="$ROOT/.build/AppDir"
OUTPUT="$ROOT/.build/Iconize-${VERSION}-x86_64.AppImage"

cargo_args=(build --release --locked)
if [[ "${ICONIZE_OFFLINE:-}" == "1" ]]; then
    cargo_args+=(--offline)
fi
(cd "$ROOT/rust" && cargo "${cargo_args[@]}")

rm -rf "$APPDIR"
mkdir -p "$APPDIR/usr/bin" "$APPDIR/usr/share/applications" "$APPDIR/usr/share/icons/hicolor/256x256/apps" "$APPDIR/usr/share/icons/hicolor/scalable/apps"

cp "$ROOT/rust/target/release/iconize" "$APPDIR/usr/bin/iconize"
cp "$ROOT/data/iconize.desktop" "$APPDIR/iconize.desktop"
cp "$ROOT/data/iconize.desktop" "$APPDIR/usr/share/applications/iconize.desktop"
cp "$ROOT/data/iconize.png" "$APPDIR/iconize.png"
cp "$ROOT/data/iconize.png" "$APPDIR/usr/share/icons/hicolor/256x256/apps/iconize.png"
cp "$ROOT/data/iconize-violet.svg" "$APPDIR/usr/share/icons/hicolor/scalable/apps/iconize.svg"

cat > "$APPDIR/AppRun" <<'EOF'
#!/bin/sh
HERE="$(dirname "$(readlink -f "$0")")"
exec "$HERE/usr/bin/iconize" "$@"
EOF
chmod -R a+rX "$APPDIR"
chmod 0755 "$APPDIR/AppRun" "$APPDIR/usr/bin/iconize"

APPIMAGETOOL=""
if [[ -n "${APPIMAGE_TOOL:-}" ]]; then
    APPIMAGETOOL="$APPIMAGE_TOOL"
elif command -v appimagetool >/dev/null 2>&1; then
    APPIMAGETOOL="$(command -v appimagetool)"
elif [[ -x "$ROOT/.build/tools/appimagetool-x86_64.AppImage" ]]; then
    APPIMAGETOOL="$ROOT/.build/tools/appimagetool-x86_64.AppImage"
elif [[ -x "$ROOT/.build/tools/appimagetool" ]]; then
    APPIMAGETOOL="$ROOT/.build/tools/appimagetool"
fi

if [[ -z "$APPIMAGETOOL" || ! -x "$APPIMAGETOOL" ]]; then
    echo "error: appimagetool not found or not executable. Set APPIMAGE_TOOL to its path, install appimagetool in PATH, or place it at .build/tools/appimagetool-x86_64.AppImage (see https://github.com/AppImage/appimagetool). It will not be downloaded automatically." >&2
    exit 1
fi

args=()
if [[ -n "${APPIMAGE_RUNTIME:-}" ]]; then
    args+=(--runtime-file "$APPIMAGE_RUNTIME")
fi
ARCH=x86_64 APPIMAGE_EXTRACT_AND_RUN=1 "$APPIMAGETOOL" "${args[@]}" "$APPDIR" "$OUTPUT"
ls -lh "$OUTPUT"
