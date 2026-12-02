#!/usr/bin/env bash
# Executed on Nalgrove by service-gates.sh.
set -euo pipefail
umask 077
root=$1
run=$2
shift 2
work=$root/runs/$run
name=checklist-gates-$run
pg=$name-pg
garage=$name-garage
cargo=$name-cargo

# One caller at a time can update the source and use the warm build path.
exec 9>"$root/lease"
flock -w 10 9 || { echo 'Another service-gate run owns the warm workspace.' >&2; exit 1; }

started=$SECONDS
creating=false
until_ready() {
    local end=$((SECONDS + $1))
    shift
    until "$@"; do
        if (( SECONDS >= end )); then return 1; fi
        sleep 1
    done
}
create_container() {
    creating=true
    # timeout runs the Docker client in a separate process group. A terminal
    # interrupt can reach our wait without interrupting the create request.
    timeout -k 2 30 docker create --rm --pull never \
        --label "checklist.service-gates.run=$name" "$@" </dev/null >/dev/null &
    wait "$!"
    creating=false
}
containers_removed() {
    local remaining
    local -a containers
    remaining=$(timeout -k 1 3 docker ps -aq --no-trunc \
        --filter "label=checklist.service-gates.run=$name") || return 1
    [[ -n $remaining ]] || return 0
    read -r -a containers <<< "${remaining//$'\n'/ }"
    timeout -k 1 4 docker stop -t 2 "${containers[@]}" >/dev/null 2>&1 || true
    # Auto-remove handles started containers. Remove any that never started.
    timeout -k 1 3 docker container rm "${containers[@]}" >/dev/null 2>&1 || true
    return 1
}
cleanup() {
    local status=$? pending launch_verified=true
    trap - EXIT
    trap '' HUP INT TERM
    if $creating; then
        # Read Bash's job PID even if the trap ran before the main wait. It
        # can be unset if the signal arrived before the first create forked.
        set +u
        pending=$!
        set -u
        if [[ -n $pending ]] && ! wait "$pending"; then
            echo "Could not verify container creation for $name." >&2
            launch_verified=false
        fi
    fi
    if until_ready 10 containers_removed && $launch_verified; then
        echo 'Disposable containers removed.'
    else
        echo "Could not verify container cleanup for $name." >&2
        status=1
    fi
    echo "Nalgrove service gates and cleanup: $((SECONDS - started))s"
    exit "$status"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
trap 'exit 129' HUP

mkdir -p "$root/server" "$root/cargo" "$root/.Trash/$run"
# Preserve unchanged source mtimes and move obsolete files out of the snapshot
# without deleting them. Cargo always sees this checkout at /scratch/server.
python3 - "$root" "$work/source.tar" "$run" <<'PY'
from pathlib import Path, PurePosixPath
import os
import sys
import tarfile

root, archive = map(Path, sys.argv[1:3])
trash = root / ".Trash" / sys.argv[3]
manifest = root / "source-files"
incoming = set()

with tarfile.open(archive) as snapshot:
    for member in snapshot:
        path = PurePosixPath(member.name)
        if not member.isfile() or len(path.parts) < 2 or path.parts[0] != "server" or ".." in path.parts:
            raise ValueError("unexpected service-gate source entry")
        if path.parts[1] == "target":
            raise ValueError("unexpected build output in source snapshot")
        incoming.add(str(path))
        destination = root / path
        payload = snapshot.extractfile(member).read()
        if not destination.exists() or destination.read_bytes() != payload:
            destination.parent.mkdir(parents=True, exist_ok=True)
            destination.write_bytes(payload)
        mode = member.mode & 0o777
        if destination.stat().st_mode & 0o777 != mode:
            os.chmod(destination, mode)

if manifest.exists():
    for old in set(manifest.read_text().splitlines()) - incoming:
        destination = trash / old
        destination.parent.mkdir(parents=True, exist_ok=True)
        (root / old).rename(destination)
manifest.write_text("".join(f"{name}\n" for name in sorted(incoming)))
archive.rename(trash / archive.name)
PY

has_s3=false
has_db=false
has_client=false
test_flags=()
for gate; do
    case $gate in
        s3_backend|object_lifecycle|object_retention|media_intake) has_s3=true; has_db=true ;;
        activity|authority|communication|identity|media_authoring|media_decisions|owner_slice|project_transfer|projects|retention_records|backup_records|review|store_admission|triages) has_db=true ;;
        client_protocol) has_client=true ;;
        *) echo "Unknown service gate: $gate" >&2; exit 2 ;;
    esac
    test_flags+=(--test "$gate")
done

# These images are already cached on Nalgrove. Pull only a missing image.
ensure_image() {
    timeout 10 docker image inspect "$1" >/dev/null 2>&1 ||
        timeout 180 docker pull "$1" >/dev/null
}
pg_image=postgres:19.0-alpine
garage_image=dxflrs/garage:v2.6.0
rust_image=rust:1.96.0-bookworm
if $has_db; then ensure_image "$pg_image"; fi
ensure_image "$rust_image"
if $has_s3; then ensure_image "$garage_image"; fi

# Host networking lets the Linux-native fixture reach both loopback services.
read -r pg_port s3_port rpc_port <<< "$(python3 - <<'PY'
import socket

with socket.socket() as pg, socket.socket() as s3, socket.socket() as rpc:
    for listener in (pg, s3, rpc):
        listener.bind(("127.0.0.1", 0))
    print(pg.getsockname()[1], s3.getsockname()[1], rpc.getsockname()[1])
PY
)"

cargo_env=(
    -e CARGO_HOME=/scratch/cargo -e CARGO_BUILD_JOBS=8 -e CARGO_TERM_COLOR=never
    -e SQLX_OFFLINE=true -e RUSTUP_TOOLCHAIN=1.96.0
)

if $has_db; then
    create_container --name "$pg" --network host \
        --tmpfs /fixture-pg:mode=1777 -e PGDATA=/fixture-pg/data -e POSTGRES_HOST_AUTH_METHOD=trust \
        -e POSTGRES_DB=checklist_2b "$pg_image" -c listen_addresses=127.0.0.1 -p "$pg_port"
    timeout -k 2 30 docker start "$pg" >/dev/null

    # Check the final PostgreSQL listener from inside its own container, after the
    # entrypoint's socket-only initialization server has stopped.
    until_ready 30 timeout 3 docker exec "$pg" pg_isready -q -h 127.0.0.1 -p "$pg_port" -U postgres -d checklist_2b ||
        { echo 'PostgreSQL readiness timed out.' >&2; exit 1; }
    version=$(timeout 10 docker exec "$pg" psql -h 127.0.0.1 -p "$pg_port" \
        -U postgres -d checklist_2b -XAtc 'SHOW server_version_num')
    [[ $version == 19???? ]]
    echo "PostgreSQL server_version_num: $version"
    cargo_env+=(-e "CHECKLIST_TEST_DATABASE_URL=postgresql://postgres@127.0.0.1:$pg_port/checklist_2b?sslmode=disable")
fi

if $has_client; then
    cargo_env+=(-e CHECKLIST_5B_SHIM=/scratch/server/target/debug/checklist)
fi

if $has_s3; then
    cat > "$work/garage.toml" <<CONFIG
metadata_dir = "/var/lib/garage/meta"
data_dir = "/var/lib/garage/data"
db_engine = "sqlite"
replication_factor = 1
rpc_bind_addr = "127.0.0.1:$rpc_port"
rpc_public_addr = "127.0.0.1:$rpc_port"
[s3_api]
s3_region = "us-east-1"
api_bind_addr = "127.0.0.1:$s3_port"
CONFIG
    # Use a public synthetic RPC value and the existing suite's public S3
    # fixture values. Keep all three out of command output.
    GARAGE_RPC_SECRET=$(printf '%064x' 1) create_container \
        --name "$garage" --network host --tmpfs /var/lib/garage \
        -e GARAGE_RPC_SECRET -e RUST_LOG=off \
        -v "$work/garage.toml:/etc/garage.toml:ro" "$garage_image" /garage server
    timeout -k 2 30 docker start "$garage" >/dev/null
    garage_cli() { timeout 10 docker exec "$garage" /garage "$@"; }
    until_ready 30 timeout 3 docker exec "$garage" /garage status >/dev/null 2>&1 ||
        { echo 'Garage readiness timed out.' >&2; exit 1; }
    node=$(garage_cli node id -q)
    garage_cli layout assign -z test -c 1G "${node%%@*}" >/dev/null 2>&1
    garage_cli layout apply --version 1 >/dev/null 2>&1

    suite="$root/server/crates/checklist-objects/src/transfer_edge/qualification/mod.rs"
    fixture_constant() {
        sed -n "s/^const $1: &str = \"\\([^\"]*\\)\";$/\\1/p" "$suite"
    }
    key=$(fixture_constant KEY)
    secret=$(fixture_constant SECRET)
    if [[ -z $key || -z $secret ]]; then
        echo 'Could not read public Garage fixture credentials.' >&2
        exit 1
    fi
    garage_cli key import --yes -n gate "$key" "$secret" >/dev/null 2>&1
    for bucket in "$(fixture_constant MANAGED)" "$(fixture_constant EXPORTS)"; do
        garage_cli bucket create "$bucket" >/dev/null 2>&1
        garage_cli bucket allow "$bucket" --key gate --read --write --owner >/dev/null 2>&1
    done
    echo 'Garage 2.6.0 initialized.'
    cargo_env+=(
        -e "CHECKLIST_TEST_S3_ADDR=127.0.0.1:$s3_port"
        -e CHECKLIST_TEST_S3_EDGE_BIN=/scratch/server/target/debug/checklist-transfer-edge
        -e CHECKLIST_TEST_S3_SCRATCH_DIR=/gate-run
    )
fi

create_container --name "$cargo" --network host \
    --tmpfs /gate-run -v "$root:/scratch" -w /scratch/server \
    --user "$(id -u):$(id -g)" "${cargo_env[@]}" "$rust_image" \
    bash -euc '
        if [[ -v CHECKLIST_5B_SHIM ]]; then
            time cargo build --locked -p checklist-cli --bin checklist
        fi
        if [[ -v CHECKLIST_TEST_S3_ADDR ]]; then
            time cargo build --locked -p checklist-objects --bin checklist-transfer-edge
        fi
        time cargo test --locked --no-fail-fast -p checklist-difftest "$@" -- --nocapture
    ' -- "${test_flags[@]}"
runner=(timeout -k 5 1050 docker start --attach "$cargo")
if $has_s3; then
    bash "$root/server/crates/checklist-difftest/tests/s3_backend/run-with-garage-log-check.sh" \
        "$garage" "${runner[@]}" </dev/null &
else
    "${runner[@]}" </dev/null &
fi
# A foreground Docker client can defer Bash's signal trap until Cargo exits.
# Waiting on the child lets the trap stop the containers immediately instead.
wait "$!"
