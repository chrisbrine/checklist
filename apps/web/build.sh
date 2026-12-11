#!/usr/bin/env bash
set -euo pipefail

app="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
server="$(cd "$app/../../server" && pwd)"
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
cargo build --locked --release -p checklist-web-core --target wasm32-unknown-unknown --target-dir "$build_target"
products="$build_target/wasm32-unknown-unknown/release"
packages="$build_target/wasm32-unknown-unknown/web-packages"
mkdir -p "$packages"
staging="$(mktemp -d "$packages/.incoming.XXXXXX")"
trap 'if [[ -d "$staging" ]]; then mv "$staging" "$server/../../.trash/"; fi' EXIT
"$bindgen" --target web --no-typescript --out-dir "$staging" "$products/checklist_web_core.wasm"
runtime=()
for file in "$app"/*.html "$app"/*.js "$app"/*.css; do
    [[ "$file" == *.test.js ]] || runtime+=("$file")
done
install -m 644 "${runtime[@]}" "$staging/"

python3 -B - "$staging" "$packages" <<'PY'
import hashlib
from pathlib import Path
import sys

staging, packages = map(Path, sys.argv[1:])

def manifest(directory):
    return [(file.name, hashlib.sha256(file.read_bytes()).hexdigest()) for file in sorted(directory.iterdir())]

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
