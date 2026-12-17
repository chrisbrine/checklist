#!/usr/bin/env bash
set -euo pipefail

script_dir=$(cd "$(dirname "$0")" && pwd)
server_dir=$(cd "$script_dir/.." && pwd)
cd "$server_dir"

cargo run --locked -p checklist-quality --bin checklist-quality -- --root .. --update-sql-catalog
