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
bulk=
creating=false
child=

owned() {
    docker container ls -a --no-trunc --filter "label=$label" --format '{{.ID}} {{.Names}}'
}
retire() {
    local id listed remaining
    [[ -n $bulk ]] || return 1
    listed=$(owned) || return 1
    if [[ -n $listed ]]; then
        id=${listed%% *}
        [[ $id =~ ^[0-9a-f]{64}$ && $listed == "$id $run" ]] || return 1
        docker container rm --force --volumes "$id" >/dev/null || return 1
    elif $creating; then
        # A failed client can return before the daemon registers the request.
        echo "Unsettled Docker create for $label. Retaining $bulk." >&2
        return 1
    fi
    remaining=$(owned) || return 1
    [[ -z $remaining ]] || return 1
    fleet-trash "$bulk"
}
consumers_stopped() {
    local states state threads
    if ! kill -0 -- "-$child" 2>/dev/null && ! kill -0 "$child" 2>/dev/null; then
        return 0
    fi
    # A subreaper can retain dead children until this runner exits.
    # Single-thread zombies hold neither files nor locks.
    states=$(ps -s "$child" -o state=,nlwp=) || return 1
    while read -r state threads; do
        [[ $state == Z && $threads == 1 ]] || return 1
    done <<< "$states"
}
stop_consumers() {
    [[ -n $child ]] || return 0
    # setsid gives this command a private group, separate from the caller.
    # Also handle a signal between fork and setsid, before the group exists.
    kill -TERM -- "-$child" 2>/dev/null || kill -TERM "$child" 2>/dev/null || true
    for _ in {1..50}; do
        if consumers_stopped; then
            wait "$child" 2>/dev/null || true
            return 0
        fi
        sleep 0.05
    done
    echo "Consumer shutdown unconfirmed for process group $child." >&2
    return 1
}
cleanup() {
    local status=$?
    trap - EXIT
    trap '' HUP INT TERM
    if ! stop_consumers || ! retire; then
        echo "PostgreSQL cleanup incomplete. Check $label and $bulk." >&2
        if (( status == 0 )); then status=1; fi
    fi
    exit "$status"
}
trap cleanup EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM
bulk=$(setsid python3 -B "$helper" bulk-dir --new "$run")
echo "Disposable PostgreSQL $label at $bulk" >&2
mkdir -m 0755 "$bulk/pgdata"
creating=true
setsid docker run -d --pull never "${caps[@]}" --label "$label" --name "$run" \
    --network "${CHECKLIST_PG_NETWORK:-none}" \
    --mount "type=bind,src=$bulk/pgdata,dst=/fixture-pg" -e PGDATA=/fixture-pg/data \
    -e POSTGRES_HOST_AUTH_METHOD=trust -e POSTGRES_DB=checklist_2b \
    postgres:19.0-alpine -c listen_addresses=127.0.0.1 -c max_connections=300 "${settings[@]}" >/dev/null
creating=false
for attempt in {1..60}; do
    if docker exec "$run" pg_isready -q -h 127.0.0.1 -U postgres -d checklist_2b; then
        CHECKLIST_PG_CONTAINER=$run setsid -- "$@" <&0 &
        child=$!
        status=0
        wait "$child" || status=$?
        exit "$status"
    fi
    sleep 0.5
done
echo "PostgreSQL did not become ready for $run" >&2
exit 1
