#!/usr/bin/env bash
set -euo pipefail
app="$(cd "$(dirname "$0")/.." && pwd)"
repo="$(cd "$app/../.." && pwd)"
cd "$repo"
[[ $# == 0 || ( $# == 1 && "$1" == --desktop ) ]] || exit 2
export CARGO_BUILD_JOBS=4
python3 -B "$app/scripts/bounded.py" 600 nice -n 10 \
    cargo run --offline --locked --manifest-path "$repo/server/Cargo.toml" \
    --bin checklist-quality --features checklist-dev-features/difftest-fixture -- --root "$repo"
/shared/bin/fleet-task -- node --test "$app/Bridge/window.test.mjs"
exec /shared/bin/fleet-task -- "$app/scripts/deploy_mac.sh" WORKTREE --check-only
