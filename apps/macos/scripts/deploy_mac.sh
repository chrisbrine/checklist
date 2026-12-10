#!/usr/bin/env bash
# Build, test, sign and install the Checklist macOS app on adama from Nalgrove.
# Usage: apps/macos/scripts/deploy_mac.sh <commit> [--check-only] [--permits /path/to/permits.plist]
set -euo pipefail

usage() {
    echo "usage: $0 <commit> [--check-only] [--permits <plist>]" >&2
    exit 2
}

(($# >= 1)) || usage
commit="$1"
shift
check_only=0
permits_local=""
while (($#)); do
    case "$1" in
        --check-only) check_only=1; shift ;;
        --permits) (($# >= 2)) || usage; permits_local="$2"; shift 2 ;;
        *) usage ;;
    esac
done

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(git -C "$script_dir" rev-parse --show-toplevel)"
sha="$(git -C "$repo_root" rev-parse --verify "${commit}^{commit}")"
if [[ -n "$permits_local" && ! -f "$permits_local" ]]; then
    echo "missing permits file: $permits_local" >&2
    exit 1
fi

# Fixed warm build folder on adama so SwiftPM keeps its incremental build graph warm.
mac_build_rel='Library/Caches/ChecklistBuild/repo'

tmp_export="$(mktemp -d /tmp/checklist-mac-export.XXXXXX)"
mac_permits=""
cleanup() {
    rm -rf "$tmp_export"
    if [[ -n "$mac_permits" ]]; then
        ssh adama "mv $(printf '%q' "$mac_permits") \"\$HOME/.Trash/\" 2>/dev/null || true" || true
    fi
}
trap cleanup EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

git -C "$repo_root" archive --format=tar "$sha" \
    apps/macos Resources/AppIcon.icns script/retire_old_bundles.py script/publication_lock.py \
    server/crates/checklist-difftest/src/move_verify |
    tar -xf - -C "$tmp_export"

ssh adama "mkdir -p \"\$HOME/$mac_build_rel\""

# Content-based rsync keeps timestamps of unchanged files so SwiftPM does not recompile modules.
rsync -rlc --delete \
    --exclude='/apps/macos/.build/' \
    --exclude='/.local/' \
    "$tmp_export/" "adama:$mac_build_rel/"

printf 'Synced commit %s to adama:~/%s\n' "$sha" "$mac_build_rel"

# Step 1: Unsigned Swift build, Swift tests, and Python script tests on adama.
ssh adama bash -s -- "$mac_build_rel" <<'REMOTE'
set -euo pipefail
export PATH="/opt/homebrew/bin:$PATH"
mac_repo="$HOME/$1"
cd "$mac_repo/apps/macos"
python3 scripts/bounded.py 900 nice -n 15 \
    swift build --package-path "$mac_repo/apps/macos" \
    --scratch-path "$mac_repo/apps/macos/.build" -Xswiftc -warnings-as-errors
python3 scripts/bounded.py 900 nice -n 15 \
    swift test --package-path "$mac_repo/apps/macos" \
    --scratch-path "$mac_repo/apps/macos/.build" -Xswiftc -warnings-as-errors
(cd "$mac_repo/apps/macos/scripts" && python3 -m unittest test_stage.py test_owner_confirmation.py)
REMOTE

if ((check_only == 1)); then
    printf 'Check-only run passed for %s\n' "$sha"
    exit 0
fi

# Step 2: Signed universal production stage and atomic install via /shared/bin/mac-signed.
if [[ -n "$permits_local" ]]; then
    mac_permits="$(ssh adama 'mktemp "$HOME/Library/Caches/ChecklistBuild/permits.plist.XXXXXX"')"
    ssh adama "chmod 0600 $(printf '%q' "$mac_permits") && cat > $(printf '%q' "$mac_permits")" < "$permits_local"
fi

mac_repo_abs="$(ssh adama "printf '%s\n' \"\$HOME/$mac_build_rel\"")"
/shared/bin/mac-signed bash "$mac_repo_abs/apps/macos/scripts/mac_stage_and_install.sh" \
    "$mac_repo_abs" "/Library/ChecklistMachine/checklist" "$mac_permits"
