#!/usr/bin/env sh
set -eu

cd /workspace

# Stable SQLx does not track offline metadata in Cargo's dep-info.
# Invalidate workspace sources before replacing metadata so a retry is safe.
sqlx_changes=$(rsync -rlcin --delete --include='/.sqlx/***' --exclude='*' /build-input/ ./)
if [ -n "$sqlx_changes" ] && [ -d crates ]; then
    find crates -type f -name '*.rs' -exec touch {} +
fi

rsync -rlc --delete --exclude=/target /build-input/ ./
