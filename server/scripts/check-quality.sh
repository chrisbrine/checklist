#!/usr/bin/env sh
set -eu

cd "$(dirname "$0")/.."
printf '%s\n' 'Checklist quality audit' >&2

mode=--collect-clippy
if [ "${1:-}" = --source-only ]; then
    mode=
    shift
fi
exec cargo run --locked -p checklist-quality --bin checklist-quality -- --root .. ${mode:+$mode} "$@"
