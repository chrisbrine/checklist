#!/usr/bin/env bash
set -euo pipefail

script_dir=$(cd "$(dirname "$0")" && pwd)
server_dir=$(cd "$script_dir/.." && pwd)
cd "$server_dir"

exec cargo run --quiet --locked --bin checklist-quality \
    --features checklist-dev-features/difftest-fixture -- --root .. --update-sql-catalog
