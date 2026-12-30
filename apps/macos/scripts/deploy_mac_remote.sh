#!/usr/bin/env bash
# Run one upload from the fixed Swift lane under a single Mac-side lock.
set -euo pipefail
export PATH="/opt/homebrew/bin:$PATH"

incoming="$1"
sha="$2"
mode="$3"
cache="$HOME/Library/Caches/ChecklistBuild"
repo="$cache/repo"

case "$incoming" in
    "$cache"/incoming.*) ;;
    *) echo 'Invalid Mac deploy input directory' >&2; exit 1 ;;
esac
[[ "${incoming%/*}" == "$cache" && -d "$incoming" && ! -L "$incoming" ]]
[[ "$mode" == check || "$mode" == prepare || "$mode" == install || "$mode" == prepare-check || "$mode" == verify ]]
exec 8>>"$incoming/.lease"
/usr/bin/lockf -t 0 8
[[ -d "$incoming/source/apps/macos" && ! -L "$incoming" ]]
trap 'mv "$incoming" "$HOME/.Trash/" || true' EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

# The driver and its operations hold this descriptor on adama. Loss of the
# calling SSH connection cannot unlock a driver that is still running.
exec 9>>"$cache/.mac-deploy.lock"
if ! /usr/bin/lockf -t 0 9; then
    echo 'Could not acquire the Mac deployment lease' >&2
    exit 1
fi
export FLEET_CHECKLIST_MAC_LEASE_FD=9

# Apple's openrsync deletes for real even with --backup-dir, so the lane never syncs with
# --delete (CL-703). lane_sync.py moves removed and replaced files to the Mac Trash.
lane_sync=(python3 -B "$incoming/lane_sync.py")
warm=(--exclude apps/macos/.build --exclude .local)
if [[ "$mode" == install || "$mode" == verify ]]; then
    [[ "$(cat "$incoming/checked-source")" == "$sha" ]]
    if ! difference="$("${lane_sync[@]}" diff "$incoming/source" "$repo" "${warm[@]}")"; then
        printf '%s\n' "$difference" | head -n 20 >&2
        echo 'Mac source changed after the unsigned checks; retry from the same commit' >&2
        exit 1
    fi
    permits=""
    if [[ -f "$incoming/permits.plist" ]]; then
        permits="$incoming/permits.plist"
    fi
    if [[ "$mode" == verify || -d "$incoming/source/apps/desktop" ]]; then
        [[ "$(cat "$incoming/checked-mode")" == "$mode" ]]
        (cd "$incoming/products" && shasum -a 256 -c SHA256SUMS)
        export TMPDIR="$incoming/tmp"
        bash "$repo/apps/macos/scripts/mac_stage_and_install.sh" "$repo" "$incoming/products/checklist" "$permits" "$mode"
    else
        bash "$repo/apps/macos/scripts/mac_stage_and_install.sh" "$repo" /Library/ChecklistMachine/checklist "$permits"
    fi
    exit 0
fi

sync_started=$SECONDS
"${lane_sync[@]}" sync "$incoming/source" "$repo" "$incoming/swift-lane" "${warm[@]}" --retire-to "$HOME/.Trash"
printf 'Synced commit %s into the warm workspace in %s s\n' "$sha" "$((SECONDS - sync_started))"

cd "$repo/apps/macos"
if [[ "$mode" == prepare-check ]]; then
    # This stage ships only the Rust host and its native bridge. Test those
    # below, independently of the installed SwiftUI client's debug receipt.
    [[ -d "$incoming/source/apps/desktop" ]]
    python3 -B -m unittest discover -s scripts -p 'test_*.py'
elif [[ -f scripts/check_deploy.py ]]; then
    if [[ "$mode" == check ]]; then
        python3 -B scripts/check_deploy.py --check-only
    else
        python3 -B scripts/check_deploy.py
    fi
else
    python3 scripts/bounded.py 900 nice -n 15 swift build --scratch-path "$PWD/.build" -Xswiftc -warnings-as-errors
    python3 scripts/bounded.py 900 nice -n 15 swift test --scratch-path "$PWD/.build" -Xswiftc -warnings-as-errors
    (cd scripts && python3 -B -m unittest test_stage.py)
fi

if [[ -d "$incoming/source/apps/desktop" ]]; then
    bash scripts/build_mac_desktop.sh "$incoming"
    if [[ "$mode" == prepare-check ]]; then
        echo verify > "$incoming/checked-mode"
    else
        echo install > "$incoming/checked-mode"
    fi
elif [[ -d "$incoming/cli/server" ]]; then
    bash "$repo/apps/macos/scripts/build_mac_cli.sh" "$incoming/cli/server" "$incoming/cli"
fi

if [[ "$mode" == check ]]; then
    printf 'Check-only run passed for %s\n' "$sha"
    exit 0
fi
printf '%s\n' "$sha" > "$incoming/checked-source"
trap - EXIT
