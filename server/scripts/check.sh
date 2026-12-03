#!/usr/bin/env sh
set -eu

cd "$(dirname "$0")/.."
./scripts/check-quality.sh --strict-clippy
printf '%s\n' 'cargo fmt --check'
cargo fmt --check
exec ./scripts/affected.sh --mode test --run "$@"
