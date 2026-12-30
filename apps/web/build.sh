#!/usr/bin/env bash
# Build the single Checklist frontend.
#   --target web    (default) Package the hash-addressed Nalgrove web release directory and print its path.
#   --target macos  Stage the same package as ChecklistApp's WebApp in an ignored directory and print its path.
#                   Set CHECKLIST_WEB_APP_DIR to choose another untracked location.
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
build_target="${CARGO_TARGET_DIR:-$server/target}"
if [[ "$build_target" != /* ]]; then
    build_target="$PWD/$build_target"
fi

find_bindgen() {
    if [[ -n "${WASM_BINDGEN:-}" ]]; then echo "$WASM_BINDGEN"; return; fi
    if command -v wasm-bindgen >/dev/null 2>&1; then command -v wasm-bindgen; return; fi
    if [[ -x "$HOME/.cargo/bin/wasm-bindgen" ]]; then echo "$HOME/.cargo/bin/wasm-bindgen"; return; fi
    local candidate
    for candidate in "$build_target"/release/deps/wasm_bindgen-*; do
        if [[ -x "$candidate" && ! -d "$candidate" && "$("$candidate" --version 2>/dev/null || true)" == 'wasm-bindgen 0.2.130' ]]; then
            echo "$candidate"
            return
        fi
    done
    echo "wasm-bindgen"
}

bindgen="$(find_bindgen)"
if [[ "$("$bindgen" --version)" != 'wasm-bindgen 0.2.130' ]]; then
    echo 'Checklist Web requires wasm-bindgen-cli 0.2.130' >&2
    exit 1
fi

cd "$server"
RUSTFLAGS="${RUSTFLAGS:+$RUSTFLAGS }-C link-arg=--keep-section=target_features" \
    cargo build --locked --profile wasm-release -p checklist-web-core --target wasm32-unknown-unknown --target-dir "$build_target" >&2
products="$build_target/wasm32-unknown-unknown/wasm-release"
packages="$build_target/wasm32-unknown-unknown/web-packages"
mkdir -p "$packages"
staging="$(mktemp -d "$packages/.incoming.XXXXXX")"
trash="$server/../../.trash"
if [[ "$OSTYPE" == darwin* ]]; then trash="$HOME/.Trash"; fi
mkdir -p "$trash"
trap 'if [[ -d "$staging" ]]; then mv "$staging" "$trash/"; fi' EXIT
"$bindgen" --target web --no-typescript --remove-name-section --remove-producers-section --out-dir "$staging" "$products/checklist_web_core.wasm"
if command -v wasm-opt >/dev/null 2>&1; then
    wasm-opt -Oz --all-features -o "$staging/checklist_web_core_bg.wasm.opt" "$staging/checklist_web_core_bg.wasm"
    mv "$staging/checklist_web_core_bg.wasm.opt" "$staging/checklist_web_core_bg.wasm"
fi
package="$(python3 -B "$app/asset_manifest.py" --package "$app" "$staging" "$packages")"
if [[ "${CHECKLIST_KEEP_WEB_PACKAGES:-0}" != 1 ]]; then
    python3 -B "$app/asset_manifest.py" --prune "$packages" "$package" "$trash" --keep 3 >/dev/null
fi

if [[ "$target" == web ]]; then
    echo "$package"
    exit 0
fi

shell="${CHECKLIST_WEB_APP_DIR:-$repository/.local/build/macos-web-shell/WebApp}"
if [[ "$shell" != /* ]]; then
    shell="$PWD/$shell"
fi
if [[ -L "$shell" ]]; then
    echo "The macOS WebApp directory cannot be a symlink: $shell" >&2
    exit 1
fi
if [[ "$shell" == "$repository"/* ]] && ! git -C "$repository" check-ignore -q "$shell/index.html"; then
    echo "The macOS WebApp directory must be outside tracked git paths: $shell" >&2
    exit 1
fi
# A file that an earlier build had and this one does not would fail the manifest. It goes to the Trash.
python3 -B "$app/asset_manifest.py" --stage "$package" "$shell" "$trash"
echo "$shell"
