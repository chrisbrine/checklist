#!/usr/bin/env bash
set -euo pipefail

app="$(cd "$(dirname "$0")/.." && pwd)"
repo="$(cd "$app/../.." && pwd)"

cd "$repo"
status=0
audit="$(
    CARGO_BUILD_JOBS=4 python3 "$app/scripts/bounded.py" 600 nice -n 10 \
        cargo run --offline --locked --manifest-path "$repo/server/Cargo.toml" \
        --bin checklist-quality --features checklist-dev-features/difftest-fixture -- --root "$repo"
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

if [[ "${1:-}" == --desktop ]]; then
    /shared/bin/fleet-task -- node --test "$app/Bridge/window.test.mjs"
    exec /shared/bin/fleet-task -- "$app/scripts/deploy_mac.sh" WORKTREE --check-only --desktop
fi

if [[ "$(uname -s)" != Darwin ]]; then
    exec /shared/bin/fleet-task -- "$app/scripts/deploy_mac.sh" WORKTREE --check-only
fi

# An audit export may link to the warm lane. Keep SwiftPM's input paths stable.
lane="$(cd "$app" && pwd -P)"
python3 "$lane/scripts/bounded.py" 900 nice -n 15 \
    swift build --package-path "$lane" --scratch-path "$lane/.build" -Xswiftc -warnings-as-errors
