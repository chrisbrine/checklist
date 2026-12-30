#!/usr/bin/env sh
set -eu

cd "$(dirname "$0")/.."
printf '%s\n' 'Checklist quality audit' >&2

mode=--collect-clippy
if [ "${1:-}" = --source-only ]; then
    mode=
    shift
fi

strict=false
explicit_target=false
for flag do
    case $flag in
        --strict-clippy) strict=true ;;
        --clippy-target) explicit_target=true ;;
    esac
done
run_quality() {
    cargo run --quiet --locked --bin checklist-quality \
        --features checklist-dev-features/difftest-fixture -- "$@"
}
if [ -n "$mode" ] && "$strict" && ! "$explicit_target" && [ "$(uname -s)" = Darwin ]; then
    # The pinned macOS toolchain cannot build the Linux C dependencies.
    # Use the same lint collector and assembled features on a native gate slot.
    status=0
    run_quality --root .. "$mode" "$@" || status=$?
    ./scripts/service-gates.sh --linux-audit --strict-clippy || status=$?
    exit "$status"
fi
exec cargo run --quiet --locked --bin checklist-quality \
    --features checklist-dev-features/difftest-fixture -- --root .. ${mode:+$mode} "$@"
