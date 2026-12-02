#!/usr/bin/env sh
set -eu

cd "$(dirname "$0")/.."
printf '%s\n' 'cargo fmt --check'
cargo fmt --check
exec ./scripts/affected.sh --run "$@"
