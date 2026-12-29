#!/usr/bin/env sh
# Cross-platform compile and test check for Checklist CLI and apps/relay (CL-1033).
# Runs native host checks for all 17 CLI/client crates + apps/relay, plus any
# installed cross-compilation target (or explicit --target <triple>).
set -eu

ROOT=$(CDPATH= cd -- "$(dirname "$0")/../.." && pwd)
SERVER="$ROOT/server"
RELAY="$ROOT/apps/relay"

CLI_PACKAGES="
checklist-cli
checklist-cli-capture
checklist-cli-claude-lineage
checklist-cli-codex-rollout
checklist-cli-container-host
checklist-cli-container-relay
checklist-cli-file-proof
checklist-cli-host
checklist-cli-native
checklist-cli-native-claude
checklist-cli-native-codex
checklist-cli-native-proof
checklist-cli-skill-status
checklist-client
checklist-client-session
checklist-client-transport
checklist-container-folder
"

CROSS_TARGETS="x86_64-pc-windows-msvc x86_64-pc-windows-gnu x86_64-unknown-linux-gnu x86_64-unknown-linux-musl"

dry_run=false
run_tests=true
explicit_targets=""

while [ $# -gt 0 ]; do
    case "$1" in
        --dry-run) dry_run=true ;;
        --check-only) run_tests=false ;;
        --target)
            shift
            [ $# -gt 0 ] || { echo "missing value for --target" >&2; exit 2; }
            explicit_targets="$explicit_targets $1"
            ;;
        -h|--help)
            echo "Usage: $0 [--dry-run] [--check-only] [--target <triple>...]"
            exit 0
            ;;
        *)
            echo "unknown option: $1" >&2
            exit 2
            ;;
    esac
    shift
done

run_cmd() {
    if "$dry_run"; then
        printf '%s\n' "$*"
    else
        "$@"
    fi
}

pkg_flags=""
for pkg in $CLI_PACKAGES; do
    pkg_flags="$pkg_flags -p $pkg"
done

# 1. Native host check (CLI/client crates + apps/relay)
# shellcheck disable=SC2086
run_cmd cargo check --manifest-path "$SERVER/Cargo.toml" --locked --all-targets $pkg_flags
run_cmd cargo check --manifest-path "$RELAY/Cargo.toml" --locked --all-targets

if "$run_tests"; then
    # shellcheck disable=SC2086
    run_cmd cargo test --manifest-path "$SERVER/Cargo.toml" --locked $pkg_flags
    run_cmd cargo test --manifest-path "$RELAY/Cargo.toml" --locked
fi

# 2. Cross-compilation compile check for requested or installed targets
targets="$explicit_targets"
if [ -z "$targets" ] && command -v rustup >/dev/null 2>&1; then
    installed=$(rustup target list --installed 2>/dev/null || true)
    host_triple=$(rustc -vV 2>/dev/null | sed -n 's/^host: //p' || true)
    for candidate in $CROSS_TARGETS; do
        if [ "$candidate" != "$host_triple" ] && printf '%s\n' "$installed" | grep -Fxq "$candidate"; then
            targets="$targets $candidate"
        fi
    done
fi

for target in $targets; do
    # shellcheck disable=SC2086
    run_cmd cargo check --manifest-path "$SERVER/Cargo.toml" --locked --target "$target" $pkg_flags
    run_cmd cargo check --manifest-path "$RELAY/Cargo.toml" --locked --target "$target"
done
