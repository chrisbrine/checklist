#!/bin/sh
set -eu
here=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
out=$(realpath -m "${1:?supply output path}")
cd "$here/../../server/edge/caddy_guard"
export GOWORK=off CGO_ENABLED=0 GOMAXPROCS=3
export CHECKLIST_CADDY_GUARD_TEST_DIR="${TMPDIR:?supply private scratch}"
go test -mod=readonly -count=1 .
go mod verify
go build -mod=readonly -buildvcs=false -trimpath -o "$out" "$here/guard.go"
go version -m "$out" | grep 'github.com/caddyserver/caddy/v2[[:space:]]v2.11.9[[:space:]]'
sha256sum "$out"
