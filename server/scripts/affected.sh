#!/usr/bin/env sh
set -eu

scripts=$(dirname "$0")
for arg do
    if [ "$arg" = --run ] && [ -x /shared/bin/fleet-task ] && [ -d /workspaces ]; then
        # Keep the shared warm target. Only disposable fixtures follow TMPDIR.
        if [ -z "${CARGO_TARGET_DIR:-}${CARGO_BUILD_TARGET_DIR:-}" ]; then
            python3 -B "$scripts/retire_test_builds.py" --apply
        fi
        case "${TMPDIR:-}" in
            /workspaces/.fleet-task-v2-*) break ;;
            *) exec /shared/bin/fleet-task -- python3 -B "$scripts/affected.py" "$@" ;;
        esac
    fi
done
exec python3 -B "$scripts/affected.py" "$@"
