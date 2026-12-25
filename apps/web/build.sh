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
trash="$server/../../.trash"
if [[ "$OSTYPE" == darwin* ]]; then trash="$HOME/.Trash"; fi
trap 'if [[ -d "$staging" ]]; then mv "$staging" "$trash/"; fi' EXIT
"$bindgen" --target web --no-typescript --out-dir "$staging" "$products/checklist_web_core.wasm"
package="$(python3 -B "$app/asset_manifest.py" --package "$app" "$staging" "$packages")"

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
