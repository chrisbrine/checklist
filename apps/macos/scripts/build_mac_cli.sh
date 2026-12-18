#!/usr/bin/env bash
# Build the Mac `checklist` CLI in the fixed warm Rust lane on adama (CL-699).
# Usage: build_mac_cli.sh <server export> <scratch folder> [target ...]
# deploy_mac.sh --cli runs it under the Mac deployment lease; alone it takes that lease.
# It builds and smoke-runs an unsigned CLI; it signs and installs nothing.
set -euo pipefail
export PATH="$HOME/.cargo/bin:/opt/homebrew/bin:$PATH"

(($# >= 2)) || { echo "usage: $0 <server export> <scratch folder> [target ...]" >&2; exit 2; }
source_dir="$1"
scratch="$2"
shift 2
(($#)) || set -- aarch64-apple-darwin
scripts="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cache="$HOME/Library/Caches/ChecklistBuild"
lane="$cache/repo/.local/cli/server"
[[ -f "$source_dir/Cargo.lock" && -d "$source_dir/crates" ]] || {
    echo "missing server export: $source_dir" >&2
    exit 1
}
if [[ -z "${FLEET_CHECKLIST_MAC_LEASE_FD:-}" ]]; then
    exec 9>>"$cache/.mac-deploy.lock"
    /usr/bin/lockf -t 0 9 || { echo 'Could not acquire the Mac deployment lease' >&2; exit 1; }
    export FLEET_CHECKLIST_MAC_LEASE_FD=9
fi

# Update the lane in place and keep target/ warm. Nothing is deleted (CL-703): removed and
# replaced source files move to the scratch folder, which then moves to the Mac Trash.
python3 -B "$scripts/lane_sync.py" sync "$source_dir" "$lane" "$scratch/rust-lane" \
    --exclude target --retire-to "$HOME/.Trash"

cd "$lane"
printf 'Toolchain: macOS %s, SDK %s, %s, %s\n' "$(sw_vers -productVersion)" \
    "$(xcrun --show-sdk-version)" "$(rustc -V)" "$(cargo -V)"
for target in "$@"; do
    # The build is offline; fetch the crates that Cargo.lock added since the last build.
    python3 -B "$scripts/bounded.py" 600 nice -n 10 cargo fetch --locked --target "$target"
    # Cargo's release default strip = "debuginfo" writes proc-macro dylibs and build
    # scripts that the macOS 27 dyld rejects ("mis-aligned LINKEDIT string pool", then
    # E0463), so only this Mac build keeps debug info. The shared release profile, and
    # with it every Linux release build, still strips.
    MACOSX_DEPLOYMENT_TARGET=14.0 CARGO_PROFILE_RELEASE_STRIP=none CARGO_BUILD_JOBS=4 \
        python3 -B "$scripts/bounded.py" 1800 nice -n 10 \
        cargo build --offline --locked --release --target "$target" -p checklist-cli
    artifact="target/$target/release/checklist"
    printf '%s %s\n' "$("$artifact" --version)" "$(shasum -a 256 "$artifact")"
done
