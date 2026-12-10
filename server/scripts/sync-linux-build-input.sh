#!/usr/bin/env sh
set -eu

workspace=${1:-/workspace}
inputs=${2:-/build-input}
cd "$workspace"

# The crates that expand SQLx queries track .sqlx through Cargo build scripts.
# Keep the conservative pre-copy invalidation for unrecognized inputs.
sqlx_changes=$(rsync -rlcin --delete --include='/.sqlx/***' --exclude='*' "$inputs/" ./)
unknown_sqlx=$(printf '%s\n' "$sqlx_changes" |
    grep -Ev '^$|^[^[:space:]]+[[:space:]]+\.sqlx/(query-[a-f0-9]{64}\.json)?$' || true)
if [ -n "$unknown_sqlx" ] && [ -d crates ]; then
    find crates -type f -name '*.rs' -exec touch {} +
fi

rsync -rlc --delete --exclude=/target "$inputs/" ./
