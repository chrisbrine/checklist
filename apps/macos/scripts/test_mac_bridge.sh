#!/usr/bin/env bash
set -euo pipefail
out="${1:?disposable directory}"
cd "$(dirname "$0")/.."
swiftc -swift-version 6 -package-name ChecklistMac -warnings-as-errors -parse-as-library \
    Sources/ChecklistTransport/PrivateFileStore.swift Sources/ChecklistQuickCapture/QuickCaptureShortcut.swift \
    Bridge/{Owner,Export,Window,Menu,Capture,OwnerTests}.swift -o "$out/owner-tests"
"$out/owner-tests" "$out"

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
