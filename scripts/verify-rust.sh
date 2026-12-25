#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd -- "$SCRIPT_DIR/.." && pwd)"
RUST_DIR="$REPO_ROOT/rust"
BIN="$RUST_DIR/target/release/iconize"

step() {
    printf '\n==> %s\n' "$1"
}

fail() {
    printf 'verify-rust: %s\n' "$1" >&2
    exit 1
}

assert_contains() {
    grep -Fq -- "$2" <<<"$1" || fail "$3: expected to contain: $2"
}

assert_not_contains() {
    if grep -Fq -- "$2" <<<"$1"; then
        fail "$3: expected not to contain: $2"
    fi
}

step "cargo fmt --all -- --check"
(cd "$RUST_DIR" && cargo fmt --all -- --check)

step "cargo test --offline"
(cd "$RUST_DIR" && cargo test --offline)

step "cargo clippy --all-targets --offline -- -D warnings"
(cd "$RUST_DIR" && cargo clippy --all-targets --offline -- -D warnings)

step "cargo build --release --offline"
(cd "$RUST_DIR" && cargo build --release --offline)

step "Isolated CLI smoke test"
SMOKE_TMP="$(mktemp -d)"
cleanup() {
    rm -rf -- "$SMOKE_TMP"
}
trap cleanup EXIT

SMOKE_HOME="$SMOKE_TMP/home"
CONFIG_HOME="$SMOKE_TMP/config"
DATA_HOME="$SMOKE_TMP/data"
CACHE_HOME="$SMOKE_TMP/cache"
RUNTIME_DIR="$SMOKE_TMP/runtime"
CONFIG_DIRS="$SMOKE_TMP/config-dirs"
DATA_DIRS="$SMOKE_TMP/data-dirs"
STATE_HOME="$SMOKE_TMP/state"
RYOKU_BASE="$SMOKE_TMP/ryoku-base"
SEARCH_DIR="$SMOKE_TMP/applications"
mkdir -p "$SMOKE_HOME" "$CONFIG_HOME" "$DATA_HOME" "$CACHE_HOME" "$RUNTIME_DIR" "$CONFIG_DIRS" "$DATA_DIRS" "$STATE_HOME" "$RYOKU_BASE" "$SEARCH_DIR"

[ -x "$BIN" ] || fail "release binary not found: $BIN"

run_iconize() {
    local -a env_args=(
        "PATH=$PATH"
        "LANG=${LANG:-C.UTF-8}"
        "HOME=$SMOKE_HOME"
        "XDG_CONFIG_HOME=$CONFIG_HOME"
        "XDG_DATA_HOME=$DATA_HOME"
        "XDG_CACHE_HOME=$CACHE_HOME"
        "XDG_RUNTIME_DIR=$RUNTIME_DIR"
        "XDG_CONFIG_DIRS=$CONFIG_DIRS"
        "XDG_DATA_DIRS=$DATA_DIRS:/usr/local/share:/usr/share"
        "XDG_STATE_HOME=$STATE_HOME"
        "APP_ICON_SWITCHER_SEARCH_DIRS=$SEARCH_DIR"
        "ICONIZE_NO_SYSTEMD=1"
        "ICONIZE_RYOKU_BASE=$RYOKU_BASE"
    )
    env -i "${env_args[@]}" "$BIN" "$@"
}

cat >"$SEARCH_DIR/zen.desktop" <<'EOF'
[Desktop Entry]
Type=Application
Name=Zen
Icon=zen
Exec=zen
EOF

ICON_PNG="$SMOKE_TMP/zen.png"
python3 -I - "$ICON_PNG" <<'PY'
import struct
import sys
import zlib

width = height = 64
raw = b"".join(b"\x00" + bytes((230, 96, 0, 255)) * width for _ in range(height))

def chunk(kind, data):
    return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data) & 0xFFFFFFFF)

png = b"\x89PNG\r\n\x1a\n"
png += chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0))
png += chunk(b"IDAT", zlib.compress(raw))
png += chunk(b"IEND", b"")
with open(sys.argv[1], "wb") as output:
    output.write(png)
PY

help_output="$(run_iconize --help)"
for command in list set doctor tray packs favorites palette; do
    grep -Eq "^[[:space:]]+$command([[:space:]]|$)" <<<"$help_output" || fail "--help does not list $command"
done

version_output="$(run_iconize --version)"
case "$version_output" in
    "Iconize 1.1.0"*) ;;
    *) fail "unexpected --version output: $version_output" ;;
esac

if unknown_output="$(run_iconize definitely-not-a-command 2>&1)"; then
    unknown_status=0
else
    unknown_status=$?
fi
[ "$unknown_status" -eq 2 ] || fail "unknown command exited $unknown_status, expected 2: $unknown_output"
assert_contains "$unknown_output" "Usage: iconize" "unknown command"

list_output="$(run_iconize list)"
grep -Eq '^zen[[:blank:]]' <<<"$list_output" || fail "list does not show zen: $list_output"

set_output="$(run_iconize set zen "$ICON_PNG" --scale 1.5)"
assert_contains "$set_output" "set zen -> " "set zen"
CONFIG_FILE="$CONFIG_HOME/iconize/config.json"
python3 -I -c 'import json, sys; data = json.load(open(sys.argv[1], encoding="utf-8")); assert data["overrides"]["zen"], data; assert data["scales"]["zen"] == 1.5, data' "$CONFIG_FILE"

run_iconize history >/dev/null

run_iconize packs save Smoke >/dev/null
packs_list="$(run_iconize packs list)"
assert_contains "$packs_list" "Smoke" "packs list"
PACK_FILE="$SMOKE_TMP/smoke.iconize"
run_iconize packs export Smoke "$PACK_FILE" >/dev/null
[ -s "$PACK_FILE" ] || fail "packs export did not create $PACK_FILE"
import_output="$(run_iconize packs import "$PACK_FILE")"
assert_contains "$import_output" "imported pack Smoke" "packs import"
packs_list="$(run_iconize packs list)"
assert_contains "$packs_list" "Smoke" "packs list after import"

run_iconize favorites add "$ICON_PNG" "Smoke Icon" >/dev/null
favorites_list="$(run_iconize favorites list)"
favorite_path="$(printf '%s\n' "$favorites_list" | awk -F '\t' 'NR == 1 { print $1 }')"
[ -n "$favorite_path" ] || fail "favorites list did not show a path: $favorites_list"
run_iconize favorites remove "$favorite_path" >/dev/null
favorites_after="$(run_iconize favorites list)"
assert_not_contains "$favorites_after" "$favorite_path" "favorites list after remove"

palette_status="$(run_iconize palette status)"
assert_contains "$palette_status" "colors" "palette status"
for target in dock tray panel; do
    grep -Eq "^$target[[:blank:]]" <<<"$palette_status" || fail "palette status does not show $target: $palette_status"
done

if doctor_json="$(run_iconize doctor --json)"; then
    doctor_status=0
else
    doctor_status=$?
fi
case "$doctor_status" in
    0|1) ;;
    *) fail "doctor --json exited $doctor_status, expected 0 or 1: $doctor_json" ;;
esac
printf '%s\n' "$doctor_json" | python3 -I -c 'import json, sys; data = json.load(sys.stdin); required = {"backend", "supported", "connected", "palette", "tray_items"}; assert required <= data.keys(), data; assert isinstance(data["palette"], dict), data; assert isinstance(data["tray_items"], list), data'

run_iconize reset zen >/dev/null
python3 -I -c 'import json, sys; data = json.load(open(sys.argv[1], encoding="utf-8")); assert "zen" not in data.get("overrides", {}), data' "$CONFIG_FILE"

printf '\nRust verification passed.\n'
