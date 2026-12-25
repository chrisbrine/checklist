#!/usr/bin/env bash
set -euo pipefail

app="$(cd "$(dirname "$0")/.." && pwd)"
repo="$(cd "$app/../.." && pwd)"
manifest="$repo/quality/checklist-quality/Cargo.toml"
if [[ ! -f "$manifest" ]]; then
    manifest="$repo/server/crates/checklist-quality/Cargo.toml"
fi

cd "$repo"
status=0
audit="$(
    CARGO_TARGET_DIR="$repo/server/target/lane-Q-swift" CARGO_BUILD_JOBS=4 \
        python3 "$app/scripts/bounded.py" 600 nice -n 10 \
        cargo run --offline --locked --manifest-path "$manifest" -- --root "$repo"
)" || status=$?

# The checker returns 1 both for findings and for an audit that could not run.
summary='^[0-9]+ files, [0-9]+ covered, [0-9]+ pending Clippy entries, [0-9]+ failures$'
if [[ "$status" -gt 1 ]] || ! tail -n 1 <<< "$audit" | grep -Eq "$summary"; then
    echo "Checklist quality checker did not complete its audit" >&2
    exit 1
fi

swift_findings="$(awk '/apps\/macos\// || /(^|[[:space:]])swift-[[:alpha:]-]+ /' <<< "$audit")"
if [[ -n "$swift_findings" ]]; then
    printf '%s\n' "$swift_findings" >&2
    exit 1
fi
echo "Swift quality check passed"

# An audit export may link to the warm lane. Keep SwiftPM's input paths stable.
lane="$(cd "$app" && pwd -P)"
python3 "$lane/scripts/bounded.py" 900 nice -n 15 \
    swift build --package-path "$lane" --scratch-path "$lane/.build" -Xswiftc -warnings-as-errors
