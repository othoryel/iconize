#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
VERSION="$(python3 -c "import re,pathlib; print(re.search(r'version = \"(.*?)\"', pathlib.Path('$ROOT/pyproject.toml').read_text()).group(1))")"
APPDIR="$ROOT/.build/AppDir"
OUTPUT="$ROOT/.build/Iconize-${VERSION}-x86_64.AppImage"

rm -rf "$APPDIR"
mkdir -p "$APPDIR/usr/lib/iconize" "$APPDIR/usr/share/applications" "$APPDIR/usr/share/icons/hicolor/256x256/apps"

cp -r "$ROOT/iconize" "$APPDIR/usr/lib/iconize/"
find "$APPDIR/usr/lib/iconize" -type d -name __pycache__ -prune -exec rm -rf {} +
cp "$ROOT/data/iconize.desktop" "$APPDIR/iconize.desktop"
cp "$ROOT/data/iconize.desktop" "$APPDIR/usr/share/applications/iconize.desktop"
cp "$ROOT/data/iconize.png" "$APPDIR/iconize.png"
cp "$ROOT/data/iconize.png" "$APPDIR/usr/share/icons/hicolor/256x256/apps/iconize.png"

cat > "$APPDIR/AppRun" <<'EOF'
#!/bin/sh
HERE="$(dirname "$(readlink -f "$0")")"
exec python3 -c 'import sys; sys.path[0] = sys.argv.pop(1); from iconize.cli import main; sys.exit(main())' "$HERE/usr/lib/iconize" "$@"
EOF
chmod +x "$APPDIR/AppRun"

args=()
if [[ -n "${APPIMAGE_RUNTIME:-}" ]]; then
    args+=(--runtime-file "$APPIMAGE_RUNTIME")
fi
ARCH=x86_64 APPIMAGE_EXTRACT_AND_RUN=1 "$ROOT/.build/tools/appimagetool-x86_64.AppImage" "${args[@]}" "$APPDIR" "$OUTPUT"
ls -lh "$OUTPUT"
