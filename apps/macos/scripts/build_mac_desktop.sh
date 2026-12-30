#!/usr/bin/env bash
# Build both programs in the existing Cargo lane while the Mac deploy lease is held.
set -euo pipefail
: "${FLEET_CHECKLIST_MAC_LEASE_FD:?desktop build requires Mac lease}"
export PATH="$HOME/.cargo/bin:/opt/homebrew/bin:$PATH"
incoming="${1:?deployment inputs}"
repo="$HOME/Library/Caches/ChecklistBuild/repo"
lane="$repo/.local/cli"
tools="$repo/apps/macos/scripts"
out="$incoming/products"
mkdir "$out"
targets=(aarch64-apple-darwin x86_64-apple-darwin)
bash "$tools/build_mac_cli.sh" "$incoming/cli/server" "$incoming/cli" "${targets[@]}"
for package in desktop macos; do
    python3 -B "$tools/lane_sync.py" sync "$repo/apps/$package" "$lane/apps/$package" \
        "$incoming/$package-lane" --exclude .build --exclude WebApp --exclude target --retire-to "$HOME/.Trash"
done
python3 -B "$tools/lane_sync.py" sync "$repo/scripts/release" "$lane/scripts/release" \
    "$incoming/release-lane" --retire-to "$HOME/.Trash"
cd "$lane/apps/desktop"
export MACOSX_DEPLOYMENT_TARGET=14.0 CARGO_PROFILE_RELEASE_STRIP=none CARGO_BUILD_JOBS=4
export CARGO_TARGET_DIR="$lane/server/target"
run() { python3 -B "$tools/bounded.py" 1800 nice -n 10 "$@"; }
run cargo fmt --check
for target in "${targets[@]}"; do
    run cargo fetch --locked --target "$target"
    run cargo build --offline --locked --release --target "$target" --features mac-bundle
done
# The smoke fixture and synthetic storage tests must stay out of the owner's profile.
mkdir "$incoming/tmp"
export TMPDIR="$incoming/tmp"
# The standalone suite covers Security.framework policy and its isolated
# Keychain. The app variant exercises the existing OwnerPrivate bridge.
run cargo test --offline --locked --release --target aarch64-apple-darwin
if [[ -f "$incoming/fixture.pem" ]]; then
    # Copy only the just-built test executable. The signed stage supplies the
    # disposable universal app required for the otherwise ignored updater test.
    cargo test --offline --locked --release --target aarch64-apple-darwin --no-run --message-format=json |
        python3 -c 'import json, shutil, sys
tests = [r["executable"] for r in map(json.loads, sys.stdin)
         if r.get("executable") and r["profile"]["test"] and r["target"]["name"] == "checklist-desktop"]
assert len(tests) == 1
shutil.copy(tests[0], sys.argv[1])' "$incoming/updater-test"
fi
run cargo test --offline --locked --release --target aarch64-apple-darwin --features mac-bundle
run cargo clippy --offline --locked --release --target aarch64-apple-darwin --all-targets \
    --features mac-bundle --no-deps -- -D warnings
run bash "$tools/test_mac_bridge.sh" "$TMPDIR"
for name in checklist-desktop checklist; do
    lipo -create "$CARGO_TARGET_DIR/aarch64-apple-darwin/release/$name" \
        "$CARGO_TARGET_DIR/x86_64-apple-darwin/release/$name" -output "$out/$name"
    arches="$(lipo -archs "$out/$name")"
    [[ "$arches" == "arm64 x86_64" || "$arches" == "x86_64 arm64" ]] || {
        echo "Invalid $name slices: $arches" >&2
        exit 1
    }
done
cd "$out"
shasum -a 256 checklist-desktop checklist > SHA256SUMS
