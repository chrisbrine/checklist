#!/usr/bin/env bash
# Build, test, sign and install the Checklist macOS app on adama from Nalgrove.
# Usage: apps/macos/scripts/deploy_mac.sh <commit> [--check-only] [--desktop] [--cli] [--permits /path/to/permits.plist]
# --cli also builds the unsigned aarch64 `checklist` CLI in the warm Rust lane (build_mac_cli.sh).
set -euo pipefail

usage() {
    echo "usage: $0 <commit> [--check-only] [--desktop] [--cli] [--permits <plist>]" >&2
    exit 2
}

(($# >= 1)) || usage
commit="$1"
shift
check_only=0
desktop=0
cli=0
permits_local=""
while (($#)); do
    case "$1" in
        --check-only) check_only=1; shift ;;
        --desktop) desktop=1; cli=1; shift ;;
        --cli) cli=1; shift ;;
        --permits) (($# >= 2)) || usage; permits_local="$2"; shift 2 ;;
        *) usage ;;
    esac
done

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(git -C "$script_dir" rev-parse --show-toplevel)"
if [[ "$commit" == WORKTREE ]]; then
    ((check_only)) || usage
    sha="working-tree"
    base="$(git -C "$repo_root" rev-parse --verify "${CHECKLIST_MAC_BASE:-HEAD}^{commit}")"
else
    sha="$(git -C "$repo_root" rev-parse --verify "${commit}^{commit}")"
fi
if [[ -n "$permits_local" && ! -f "$permits_local" ]]; then
    echo "missing permits file: $permits_local" >&2
    exit 1
fi
if [[ -n "${CHECKLIST_MAC_FIXTURE_CA:-}" ]]; then
    ((desktop && check_only)) || usage
    [[ -f "$CHECKLIST_MAC_FIXTURE_CA" && ! -L "$CHECKLIST_MAC_FIXTURE_CA" ]] || usage
fi

if ((check_only == 0 || desktop)); then
    git_dir="$(git -C "$repo_root" rev-parse --path-format=absolute --git-common-dir)"
    exec {signing_lock}>>"$git_dir/checklist-mac-signing.lock"
    flock -n "$signing_lock" || { echo 'Another Checklist signed deployment is active' >&2; exit 1; }
fi

tmp_export="$(mktemp -d ${TMPDIR:-/tmp}/checklist-mac-export.XXXXXX)"
remote_export=""
cleanup() {
    local result=$?
    mv -- "$tmp_export" "$repo_root/../.trash/" || printf 'Retained temporary export %s\n' "$tmp_export" >&2
    if ((result != 0)) && [[ -n "$remote_export" ]]; then
        local incoming lease
        incoming="$(printf '%q' "$remote_export")"
        lease="$(printf '%q' "$remote_export/.lease")"
        ssh -o ConnectTimeout=5 adama "if [[ -d $incoming ]] &&
            ! /usr/bin/lockf -s -k -t 3 $lease bash -c '[[ ! -d \"\$1\" ]] || mv \"\$1\" \"\$HOME/.Trash/\"' _ $incoming; then
            [[ ! -d $incoming ]]; fi" ||
            printf 'Could not retire Mac deployment inputs at %s\n' "$remote_export" >&2
    fi
}
trap cleanup EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

export_source() {
    local destination="$1"
    shift
    mkdir "$destination"
    if [[ "$commit" == WORKTREE && "$1" == server ]]; then
        # A Mac qualification must not ship unrelated in-progress server edits.
        printf 'Building CLI and shared crates from %s\n' "$base"
        git -C "$repo_root" archive --format=tar "$base" server | tar -xf - -C "$destination"
    elif [[ "$commit" == WORKTREE ]]; then
        if ((desktop)); then
            # Read the reviewed pin from the same revision as the shared crates.
            local pin=apps/macos/Bundle/WebApp.sha256
            git -C "$repo_root" archive --format=tar "$base" "$pin" | tar -xf - -C "$destination"
            set -- "$@" ":(exclude)$pin"
        fi
        # Include new Mac bridge files and only tracked desktop source. Other
        # desktop work may be growing in an uncommitted module in this checkout.
        {
            git -C "$repo_root" ls-files --cached -z -- "$@"
            git -C "$repo_root" ls-files --others --exclude-standard -z -- apps/macos
            if ((desktop)); then
                git -C "$repo_root" ls-files --others --exclude-standard -z -- apps/desktop/build.rs
            fi
        } |
            tar -C "$repo_root" --null -T - -cf - | tar -xf - -C "$destination"
    else
        git -C "$repo_root" archive --format=tar "$sha" "$@" | tar -xf - -C "$destination"
    fi
}

paths=(apps/macos Resources/AppIcon.icns script/retire_old_bundles.py script/publication_lock.py)
if ((desktop)); then
    paths+=(apps/desktop)
fi
export_source "$tmp_export/source" "${paths[@]}"
if ((cli == 1)); then
    [[ -f "$tmp_export/source/apps/macos/scripts/build_mac_cli.sh" ]] ||
        { echo "commit $sha has no Mac CLI build step" >&2; exit 1; }
    export_source "$tmp_export/cli" server
fi
# The driver and its lane sync come from the commit. Older commits' drivers sync the Swift
# lane with rsync --delete, which deletes for real on adama (CL-703), so they get this one.
tools="$tmp_export/source/apps/macos/scripts"
if [[ -f "$tools/web_assets.py" ]]; then
    digest="$(cat "$tmp_export/source/apps/macos/Bundle/WebApp.sha256")"
    web="${CHECKLIST_WEB_APP_DIR:-$repo_root/server/target/wasm32-unknown-unknown/web-packages/$digest}"
    python3 -B "$tools/web_assets.py" "$web" "$tmp_export/source/apps/macos/WebApp"
fi
if [[ ! -f "$tools/lane_sync.py" ]]; then
    tools="$script_dir"
fi
cp "$tools/deploy_mac_remote.sh" "$tmp_export/run.sh"
cp "$tools/lane_sync.py" "$tmp_export/lane_sync.py"
if [[ -n "${CHECKLIST_MAC_FIXTURE_CA:-}" ]]; then
    # Only the test driver's public certificate crosses the loopback tunnel.
    cp "$CHECKLIST_MAC_FIXTURE_CA" "$tmp_export/fixture.pem"
fi
printf 'Mac deploy driver SHA-256 %s, lane sync SHA-256 %s\n' "$(sha256sum "$tmp_export/run.sh" | cut -d' ' -f1)" \
    "$(sha256sum "$tmp_export/lane_sync.py" | cut -d' ' -f1)"

upload_started=$SECONDS
remote_export="$(ssh adama 'cache="$HOME/Library/Caches/ChecklistBuild"; mkdir -p "$cache" && mktemp -d "$cache/incoming.XXXXXX"')"
rsync -rl "$tmp_export/" "adama:$remote_export/"
if ((check_only == 0)) && [[ -n "$permits_local" ]]; then
    ssh adama "umask 077; cat > $(printf '%q' "$remote_export/permits.plist")" < "$permits_local"
fi
printf 'Uploaded commit %s inputs in %s s\n' "$sha" "$((SECONDS - upload_started))"

if ((desktop && check_only)); then
    ssh adama "bash $(printf '%q ' "$remote_export/run.sh" "$remote_export" "$sha" prepare-check)"
    /shared/bin/mac-signed bash "$remote_export/run.sh" "$remote_export" "$sha" verify
elif ((check_only == 1)); then
    ssh adama "bash $(printf '%q ' "$remote_export/run.sh" "$remote_export" "$sha" check)"
else
    ssh adama "bash $(printf '%q ' "$remote_export/run.sh" "$remote_export" "$sha" prepare)"
    /shared/bin/mac-signed bash "$remote_export/run.sh" "$remote_export" "$sha" install
fi
