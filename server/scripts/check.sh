#!/usr/bin/env sh
set -eu

cd "$(dirname "$0")/.."
# Test images are a Gitea package pinned by ../assets.lock.json (media never goes in git).
if [ ! -f crates/checklist-store-media-inspection/fixtures/icon-vp8-1024.webp ]; then
  (cd .. && fleet-assets fetch --group media-fixtures)
fi
./scripts/check-quality.sh --strict-clippy
printf '%s\n' 'cargo fmt --check'
cargo fmt --check
exec ./scripts/affected.sh --mode test --run "$@"
