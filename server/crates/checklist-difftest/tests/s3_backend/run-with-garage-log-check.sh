#!/usr/bin/env bash
set -euo pipefail

if (( $# < 2 )); then
    echo "usage: bash $0 GARAGE_CONTAINER GATE_COMMAND [ARG ...]" >&2
    exit 2
fi
garage=$1
shift

profile=$(docker inspect --type container --format \
    '{{range .Config.Env}}{{if eq . "RUST_LOG=off"}}off{{end}}{{end}}' "$garage")
if [[ $profile != off ]]; then
    echo '2C requires Garage RUST_LOG=off' >&2
    exit 1
fi

status=0
"$@" || status=$?
# Scan the whole disposable container log. Emit counts only, even on failure.
if ! markers=$(docker logs -- "$garage" 2>&1 | LC_ALL=C awk '
    tolower($0) ~ /x(-|%2d)amz(-|%2d)signature/ { ++count }
    END { print count + 0 }
'); then
    echo '2C could not read the Garage log' >&2
    exit 1
fi
echo "2C Garage log lines with signed-query markers: $markers"
[[ $markers == 0 ]] || exit 1
exit "$status"
