#!/usr/bin/env bash
set -euo pipefail
out="${1:?disposable directory}"
cd "$(dirname "$0")/.."
swift build --scratch-path "$PWD/.build" --product ChecklistBridgeChecks -Xswiftc -warnings-as-errors
bin="$(swift build --scratch-path "$PWD/.build" --show-bin-path)"
"$bin/ChecklistBridgeChecks" "$out"

# Exercise the actual retention policy with disposable bundles only. Isolate the
# ledger, lock, application root and test Trash inside the checked upload.
fixture="$out/retention"
apps="$fixture/Applications"
old="$apps/.Checklist-previous-20261201T000000Z-1.app"
keep="$apps/.Checklist-previous-20261202T000000Z-2.app"
later="$apps/.Checklist-previous-20261203T000000Z-3.app"
mkdir "$fixture"
mkdir -p "$apps/Checklist.app" "$old" "$keep" "$later" "$apps/.Checklist-incoming-test.app"
echo retained > "$old/fixture"
HOME="$fixture" CHECKLIST_TRASH_DIR="$fixture/.Trash" python3 -B ../../script/retire_old_bundles.py \
    --applications-root "$apps" --after-install --keep "$keep"
[[ -d "$apps/Checklist.app" && -d "$keep" && -d "$later" && -d "$apps/.Checklist-incoming-test.app" ]]
[[ ! -e "$old" && "$(cat "$fixture/.Trash"/.Checklist-previous-*.app/fixture)" == retained ]]
echo 'Rollback and concurrent bundles retained, older disposable bundle verified in test Trash'
