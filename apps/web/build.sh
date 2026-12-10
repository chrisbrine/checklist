#!/usr/bin/env bash
set -euo pipefail

app="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
server="$(cd "$app/../../server" && pwd)"
bindgen="${WASM_BINDGEN:-wasm-bindgen}"
if [[ "$("$bindgen" --version)" != 'wasm-bindgen 0.2.130' ]]; then
    echo 'Checklist Web requires wasm-bindgen-cli 0.2.130' >&2
    exit 1
fi

cd "$server"
cargo build --locked --release -p checklist-web-core --target wasm32-unknown-unknown --target-dir "$server/target"
products="$server/target/wasm32-unknown-unknown/release"
packages="$server/target/wasm32-unknown-unknown/web-packages"
mkdir -p "$packages"
staging="$(mktemp -d "$packages/.incoming.XXXXXX")"
trap 'if [[ -d "$staging" ]]; then mv "$staging" "$server/../../.trash/"; fi' EXIT
"$bindgen" --target web --no-typescript --out-dir "$staging" "$products/checklist_web_core.wasm"
install -m 644 "$app/index.html" "$app/main.js" "$app/read.js" "$app/events.js" "$app/style.css" "$staging/"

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
