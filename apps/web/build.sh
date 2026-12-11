#!/usr/bin/env bash
# Build the single Checklist frontend.
#   --target web    (default) Package the hash-addressed Nalgrove web release directory and print its path.
#   --target macos  Build the same package, then stage it as the WKWebView shell's WebApp directory (ignored by
#                   git) and print that path. Set CHECKLIST_WEB_APP_DIR to choose another untracked location.
set -euo pipefail

target=web
while (($#)); do
    case "$1" in
        --target) target="${2:-}"; shift 2 ;;
        --target=*) target="${1#--target=}"; shift ;;
        *) echo "usage: build.sh [--target web|macos]" >&2; exit 2 ;;
    esac
done
if [[ "$target" != web && "$target" != macos ]]; then
    echo "usage: build.sh [--target web|macos]" >&2
    exit 2
fi

app="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
server="$(cd "$app/../../server" && pwd)"
repository="$(cd "$app/../.." && pwd)"
bindgen="${WASM_BINDGEN:-wasm-bindgen}"
build_target="${CARGO_TARGET_DIR:-$server/target}"
if [[ "$build_target" != /* ]]; then
    build_target="$PWD/$build_target"
fi
if [[ "$("$bindgen" --version)" != 'wasm-bindgen 0.2.130' ]]; then
    echo 'Checklist Web requires wasm-bindgen-cli 0.2.130' >&2
    exit 1
fi

cd "$server"
cargo build --locked --release -p checklist-web-core --target wasm32-unknown-unknown --target-dir "$build_target" >&2
products="$build_target/wasm32-unknown-unknown/release"
packages="$build_target/wasm32-unknown-unknown/web-packages"
mkdir -p "$packages"
staging="$(mktemp -d "$packages/.incoming.XXXXXX")"
trap 'if [[ -d "$staging" ]]; then mv "$staging" "$server/../../.trash/"; fi' EXIT
"$bindgen" --target web --no-typescript --out-dir "$staging" "$products/checklist_web_core.wasm"
runtime=()
for file in "$app"/*.html "$app"/*.js "$app"/*.css "$app"/*.webmanifest; do
    [[ "$file" == *.test.js ]] || runtime+=("$file")
done
install -m 644 "${runtime[@]}" "$staging/"

package="$(python3 -B - "$staging" "$packages" <<'PY'
import hashlib
from pathlib import Path
import sys

staging, packages = map(Path, sys.argv[1:])
# The exact Milestone 4 release inventory; Fleet web_release.py refuses any other file set.
EXPECTED = {
    "index.html", "style.css", "manifest.webmanifest", "checklist_web_core.js", "checklist_web_core_bg.wasm",
    *(name + ".js" for name in (
        "main", "read", "events", "app", "layout", "main-pane", "detail-pane", "cache", "loader", "routes", "live",
        "dom", "tickets-view", "filters-view", "detail-view", "inbox-view", "agents-view", "project-view",
        "media-view", "host", "write-view")),
}

def manifest(directory):
    return [(file.name, hashlib.sha256(file.read_bytes()).hexdigest()) for file in sorted(directory.iterdir())]

names = {file.name for file in staging.iterdir()}
if names != EXPECTED:
    sys.exit(f"unexpected web asset inventory: missing {sorted(EXPECTED - names)}, extra {sorted(names - EXPECTED)}")
files = manifest(staging)
digest = hashlib.sha256(repr(files).encode()).hexdigest()
destination = packages / digest
try:
    staging.rename(destination)
except OSError:
    if not destination.is_dir() or manifest(destination) != files:
        raise
print(destination)
PY
)"

if [[ "$target" == web ]]; then
    echo "$package"
    exit 0
fi

shell="${CHECKLIST_WEB_APP_DIR:-$repository/.local/build/macos-web-shell/WebApp}"
if [[ "$shell" != /* ]]; then
    shell="$PWD/$shell"
fi
if [[ "$shell" == "$repository"/* ]] && ! git -C "$repository" check-ignore -q "$shell/index.html"; then
    echo "The macOS WebApp directory must be outside tracked git paths: $shell" >&2
    exit 1
fi
mkdir -p "$shell"
rsync -rlc --delete --chmod=F644,D755 "$package/" "$shell/"
echo "$shell"
