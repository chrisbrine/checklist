#!/usr/bin/env bash
# Build, test, sign and install the Checklist macOS app on adama from Nalgrove.
# Usage: apps/macos/scripts/deploy_mac.sh <commit> [--check-only] [--cli] [--permits /path/to/permits.plist]
# --cli also builds the unsigned aarch64 `checklist` CLI in the warm Rust lane (build_mac_cli.sh).
set -euo pipefail

usage() {
    echo "usage: $0 <commit> [--check-only] [--cli] [--permits <plist>]" >&2
    exit 2
}

(($# >= 1)) || usage
commit="$1"
shift
check_only=0
cli=0
permits_local=""
while (($#)); do
    case "$1" in
        --check-only) check_only=1; shift ;;
        --cli) cli=1; shift ;;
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

if ((check_only == 0)); then
    git_dir="$(git -C "$repo_root" rev-parse --path-format=absolute --git-common-dir)"
    exec {signing_lock}>>"$git_dir/checklist-mac-signing.lock"
    flock -n "$signing_lock" || { echo 'Another Checklist signed deployment is active' >&2; exit 1; }
fi

tmp_export="$(mktemp -d /tmp/checklist-mac-export.XXXXXX)"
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

mkdir "$tmp_export/source"
git -C "$repo_root" archive --format=tar "$sha" \
    apps/macos Resources/AppIcon.icns script/retire_old_bundles.py script/publication_lock.py \
    server/crates/checklist-difftest/src/move_verify |
    tar -xf - -C "$tmp_export/source"
if ((cli == 1)); then
    [[ -f "$tmp_export/source/apps/macos/scripts/build_mac_cli.sh" ]] ||
        { echo "commit $sha has no Mac CLI build step" >&2; exit 1; }
    mkdir "$tmp_export/cli"
    git -C "$repo_root" archive --format=tar "$sha" server | tar -xf - -C "$tmp_export/cli"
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
printf 'Mac deploy driver SHA-256 %s, lane sync SHA-256 %s\n' "$(sha256sum "$tmp_export/run.sh" | cut -d' ' -f1)" \
    "$(sha256sum "$tmp_export/lane_sync.py" | cut -d' ' -f1)"

upload_started=$SECONDS
remote_export="$(ssh adama 'cache="$HOME/Library/Caches/ChecklistBuild"; mkdir -p "$cache" && mktemp -d "$cache/incoming.XXXXXX"')"
rsync -rl "$tmp_export/" "adama:$remote_export/"
if ((check_only == 0)) && [[ -n "$permits_local" ]]; then
    ssh adama "umask 077; cat > $(printf '%q' "$remote_export/permits.plist")" < "$permits_local"
fi
printf 'Uploaded commit %s inputs in %s s\n' "$sha" "$((SECONDS - upload_started))"

if ((check_only == 1)); then
    ssh adama "bash $(printf '%q ' "$remote_export/run.sh" "$remote_export" "$sha" check)"
else
    ssh adama "bash $(printf '%q ' "$remote_export/run.sh" "$remote_export" "$sha" prepare)"
    /shared/bin/mac-signed bash "$remote_export/run.sh" "$remote_export" "$sha" install
fi
