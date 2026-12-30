#!/usr/bin/env bash
# Runs on adama inside /shared/bin/mac-signed. Stages a universal production Checklist.app
# with Hardened Runtime and zero Keychain API imports, then atomically installs it to
# /Applications/Checklist.app while keeping /Applications/.Checklist-previous-*.app for rollback.
set -euo pipefail
umask 022
export PATH="/opt/homebrew/bin:$PATH"

repo="${1:?fixed Mac build repo path}"
cli="${2:-/Library/ChecklistMachine/checklist}"
permits="${3:-}"
mode="${4:-install}"
[[ "$mode" == verify || "$mode" == install ]]
dest=/Applications/Checklist.app
team=M97PTQ2G59

[[ -d "$repo/apps/macos" ]] || { echo "missing Mac build repo: $repo" >&2; exit 1; }
[[ -f "$cli" ]] || { echo "missing universal CLI: $cli" >&2; exit 1; }
[[ -n "${FLEET_SIGNING_KEYCHAIN:-}" ]] || { echo "must run under /shared/bin/mac-signed" >&2; exit 1; }

# Resolve the exact SHA-1 fingerprint of the Developer ID identity inside the temporary keychain
# without printing any identity hash or secret (no early awk exit so pipefail never sees SIGPIPE).
identities="$(security find-identity -v -p codesigning "$FLEET_SIGNING_KEYCHAIN")"
CHECKLIST_SIGN_IDENTITY="$(
    awk -v team="($team)" '!found && /Developer ID Application:/ && index($0, team) { print $2; found=1 }' <<< "$identities"
)"
[[ "$CHECKLIST_SIGN_IDENTITY" =~ ^[0-9A-Fa-f]{40}$ ]] || {
    echo "no Developer ID Application identity for team $team in temporary keychain" >&2
    exit 1
}
export CHECKLIST_SIGN_IDENTITY

stage_args=(--production --configuration release --cli "$cli")
if [[ "$mode" == verify ]]; then stage_args+=(--check-only); fi
if [[ -n "$permits" ]]; then
    stage_args+=(--permits "$permits")
fi
stage_out="$(python3 "$repo/apps/macos/scripts/stage.py" "${stage_args[@]}")"
printf '%s\n' "$stage_out"

staged_bundle="$(awk '!found && /^Stage: / { sub(/^Stage: /, ""); print; found=1 }' <<< "$stage_out")"
bundle_sha="$(awk '!found && /^Signed bundle SHA-256: / { sub(/^Signed bundle SHA-256: /, ""); print; found=1 }' <<< "$stage_out")"
[[ -d "$staged_bundle" && "$bundle_sha" =~ ^[0-9a-f]{64}$ ]] || {
    echo "stage.py did not return a verified bundle and digest" >&2
    exit 1
}
stage_parent="$(dirname "$staged_bundle")"

{
    trap 'mv "$stage_parent" "$HOME/.Trash/$(basename "$stage_parent")-$(uuidgen)"' EXIT
    test "$(/usr/libexec/PlistBuddy -c 'Print CFBundleIdentifier' "$staged_bundle/Contents/Info.plist")" == org.checklist.app
    "$staged_bundle/Contents/MacOS/checklist" --version
    # Both probes must pass before an installation can interact with the live app.
    status=0
    "$staged_bundle/Contents/MacOS/ChecklistApp" --verify-continuity || status=1
    "$staged_bundle/Contents/MacOS/ChecklistApp" --smoke-test || status=1
    fixture="$(dirname "$(dirname "$cli")")/fixture.pem"
    if [[ "$mode" == verify && -f "$fixture" ]]; then
        "$staged_bundle/Contents/MacOS/ChecklistApp" --smoke-test --fixture-ca "$fixture" || status=1
        rehearsal="$(dirname "$fixture")/updater-test"
        if [[ -x "$rehearsal" ]]; then
            CHECKLIST_TEST_SIGNED_APP="$staged_bundle" "$rehearsal" --ignored --exact \
                updater::rehearsal::mac_test::signed_app_update_launch_and_rollback --nocapture || status=1
        fi
    fi
    ((status == 0)) || exit 1
}
if [[ "$mode" == verify ]]; then
    printf 'Signed check-only stage passed. Installed Checklist was untouched.\n'
    exit 0
fi

install_id="$(date -u +%Y%m%dT%H%M%SZ)-$$"
incoming="/Applications/.Checklist-incoming-$install_id.app"
previous="/Applications/.Checklist-previous-$install_id.app"
rejected="/Applications/.Checklist-rejected-$install_id.app"
had_previous=0
was_running=0
swapped=0
verified=0

[[ ! -e "$incoming" && ! -L "$incoming" && ! -e "$previous" && ! -L "$previous" && ! -e "$rejected" && ! -L "$rejected" ]] || {
    echo "install paths already exist; reconcile before retrying" >&2
    exit 1
}

restore_on_failure() {
    local rc=$?
    local restored=0
    trap - EXIT HUP INT TERM
    if ((rc == 0)); then return; fi
    if ((verified == 0)); then
        if ((swapped == 1)) && [[ -e "$dest" || -L "$dest" ]]; then
            mv "$dest" "$rejected" 2>/dev/null || true
        fi
        if ((had_previous == 1)) && [[ -d "$previous" && ! -e "$dest" ]]; then
            if mv "$previous" "$dest"; then
                restored=1
            fi
        fi
        if [[ -e "$rejected" ]]; then
            mv "$rejected" "$HOME/.Trash/$(basename "$rejected")" 2>/dev/null || true
        fi
        if ((was_running == 1 && swapped == 1 && had_previous == 1 && restored == 1)); then
            open -g -a "$dest" >/dev/null 2>&1 || true
        fi
    fi
    if [[ -e "$incoming" ]]; then
        mv "$incoming" "$HOME/.Trash/.Checklist-failed-$install_id.app" 2>/dev/null || true
    fi
    if [[ -d "$stage_parent" ]]; then
        mv "$stage_parent" "$HOME/.Trash/$(basename "$stage_parent")-failed-$install_id" 2>/dev/null || true
    fi
    exit "$rc"
}
trap restore_on_failure EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

if [[ -L "$dest" ]]; then
    echo "refusing to replace symlink at $dest" >&2
    exit 1
fi
if [[ -e "$dest" ]]; then
    existing_id="$(/usr/libexec/PlistBuddy -c 'Print CFBundleIdentifier' "$dest/Contents/Info.plist" 2>/dev/null || true)"
    [[ "$existing_id" == "org.checklist.app" ]] || {
        echo "refusing to replace unrelated app at $dest ($existing_id)" >&2
        exit 1
    }
    codesign_info="$(codesign -d --verbose=4 "$dest" 2>&1 || true)"
    existing_team="$(awk -F= '!found && /^TeamIdentifier=/ { print $2; found=1 }' <<< "$codesign_info")"
    [[ "$existing_team" == "$team" ]] || {
        echo "refusing to replace app signed by unexpected team ($existing_team)" >&2
        exit 1
    }
    codesign --verify --deep --strict "$dest"
    had_previous=1
fi

ditto "$staged_bundle" "$incoming"
[[ -f "$incoming/Contents/Resources/AppIcon.icns" ]] || { echo "staged bundle missing AppIcon.icns" >&2; exit 1; }
codesign --verify --deep --strict "$incoming"
python3 -B "$repo/apps/macos/scripts/web_assets.py" "$incoming/Contents/Resources/WebApp"
PYTHONPATH="$repo/apps/macos/scripts" python3 -c \
    'import pathlib, sys, stage; stage.verify_no_keychain_imports(pathlib.Path(sys.argv[1]))' \
    "$incoming/Contents/MacOS/ChecklistApp"

# Quit only the installed /Applications/Checklist.app process if running.
app_exec="$dest/Contents/MacOS/ChecklistApp"
if pgrep -f "^${app_exec}(\$|[[:space:]])" >/dev/null 2>&1; then
    was_running=1
    osascript -e 'tell application id "org.checklist.app" to quit' >/dev/null 2>&1 || true
    for _ in 1 2 3 4 5; do
        pgrep -f "^${app_exec}(\$|[[:space:]])" >/dev/null 2>&1 || break
        sleep 1
    done
    pkill -f "^${app_exec}(\$|[[:space:]])" >/dev/null 2>&1 || true
fi

if ((had_previous == 1)); then
    mv "$dest" "$previous"
fi
swapped=1
mv "$incoming" "$dest"
touch "$dest"
/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f "$dest" >/dev/null 2>&1 || true

codesign --verify --deep --strict "$dest"
installed_arches="$(lipo -archs "$dest/Contents/MacOS/ChecklistApp")"
[[ "$installed_arches" == *arm64* && "$installed_arches" == *x86_64* ]] || {
    echo "installed app is not universal: $installed_arches" >&2
    exit 1
}
verified=1
if ((was_running == 1)); then
    open -g -a "$dest" >/dev/null 2>&1 || true
fi

mkdir -p "$repo/.local/build"
python3 - "$repo/.local/build/last-install.json" "$dest" "$previous" "$had_previous" "$bundle_sha" <<'PY'
import json, sys
from pathlib import Path
out, dest, prev, had, sha = sys.argv[1:]
record = {
    "installed": dest,
    "previous_bundle": prev if had == "1" else None,
    "signed_bundle_sha256": sha,
}
Path(out).write_text(json.dumps(record, indent=2) + "\n")
PY

# Move older unused .Checklist-*.app bundles to the Trash, keeping the immediate previous bundle.
keep_arg=""
if ((had_previous == 1)); then
    keep_arg="$previous"
fi
if ! python3 "$repo/script/retire_old_bundles.py" --after-install --keep "$keep_arg"; then
    echo "Warning: old Checklist bundles could not all move to the Trash" >&2
fi

# Move the temporary stage assembly directory to the Trash (never permanent delete).
mv "$stage_parent" "$HOME/.Trash/$(basename "$stage_parent")-$install_id" 2>/dev/null || true

trap - EXIT HUP INT TERM
printf 'Installed %s (sha256=%s, arches=%s)\n' "$dest" "$bundle_sha" "$installed_arches"
if ((had_previous == 1)); then
    printf 'Rollback bundle retained at %s\n' "$previous"
fi
