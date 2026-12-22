#!/usr/bin/env bash
# Run a host command against a private PG 19 fixture on the Fleet HDD.
# A supplied network belongs to the caller. No ports are published.
set -euo pipefail
durable=false
if [[ ${1-} == --durable ]]; then durable=true; shift; fi
if [[ ${1-} != -- || $# -lt 2 ]]; then
    echo "Usage: $0 [--durable] -- COMMAND [ARG...]" >&2
    exit 2
fi
shift
helper=$(dirname -- "$0")/disposable_caps.py
caps_text=$(python3 -B "$helper" flags --role pg)
mapfile -t caps <<< "$caps_text"
settings=()
if ! $durable; then
    pg_text=$(python3 -B "$helper" pg-args)
    mapfile -t settings <<< "$pg_text"
fi
run=checklist-pg-$(python3 -B -c 'import uuid; print(uuid.uuid4())')
label=org.checklist.test.pg-run=$run
bulk=$(python3 -B "$helper" bulk-dir --new "$run")
child=

owned() {
    docker container ls -a --no-trunc --filter "label=$label" --format '{{.ID}} {{.Names}}'
}
retire() {
    local id listed remaining
    listed=$(owned) || return 1
    if [[ -n $listed ]]; then
        id=${listed%% *}
        [[ $id =~ ^[0-9a-f]{64}$ && $listed == "$id $run" ]] || return 1
        docker container rm --force --volumes "$id" >/dev/null || return 1
    fi
    remaining=$(owned) || return 1
    [[ -z $remaining ]] || return 1
    fleet-trash "$bulk"
}
cleanup() {
    local status=$?
    trap - EXIT
    trap '' HUP INT TERM
    if [[ -n $child ]]; then
        kill -TERM "$child" 2>/dev/null || true
        wait "$child" || true
    fi
    if ! retire; then
        echo "PostgreSQL cleanup incomplete. Check $label and $bulk." >&2
        if (( status == 0 )); then status=1; fi
    fi
    exit "$status"
}
trap cleanup EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM
echo "Disposable PostgreSQL $label at $bulk" >&2
mkdir -m 0755 "$bulk/pgdata"
docker run -d --pull never "${caps[@]}" --label "$label" --name "$run" \
    --network "${CHECKLIST_PG_NETWORK:-none}" \
    --mount "type=bind,src=$bulk/pgdata,dst=/fixture-pg" -e PGDATA=/fixture-pg/data \
    -e POSTGRES_HOST_AUTH_METHOD=trust -e POSTGRES_DB=checklist_2b \
    postgres:19.0-alpine -c listen_addresses=127.0.0.1 "${settings[@]}" >/dev/null
for attempt in {1..60}; do
    if docker exec "$run" pg_isready -q -h 127.0.0.1 -U postgres -d checklist_2b; then
        CHECKLIST_PG_CONTAINER=$run "$@" <&0 &
        child=$!
        status=0
        wait "$child" || status=$?
        child=
        exit "$status"
    fi
    sleep 0.5
done
echo "PostgreSQL did not become ready for $run" >&2
exit 1
