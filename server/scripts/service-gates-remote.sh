#!/usr/bin/env bash
# Executed on Nalgrove by service-gates.sh.
set -euo pipefail
umask 077
check_gate_quality() {
    local checker=$name-quality
    local -a flags=(--clippy-assembled)
    if [[ ${CHECKLIST_GATE_STRICT:-false} == true ]]; then flags+=(--strict-clippy); fi
    # The rustc metadata probe creates a temporary directory in its cwd.
    create_container 6g --name "$checker" --network "$network" --cgroupns private \
        "${external_mounts[@]}" -v "$lane/server:/scratch/server" \
        -v "$lane/cargo:/scratch/cargo" -w /scratch/server --user "$(id -u):$(id -g)" \
        -e CARGO_HOME=/scratch/cargo -e CARGO_BUILD_JOBS=8 -e CARGO_TERM_COLOR=never \
        "$rust_image" sh scripts/check-quality.sh "${flags[@]}"
    timeout -k 5 600 docker start --attach "$checker" </dev/null &
    wait "$!"
}

build_selected_gates() {
    local -a helpers=() features=()
    local status=0 builder=$name-build
    if $has_client; then helpers+=(checklist); fi
    if $has_stdio_fixture; then helpers+=(checklist-stdio-fixture); fi
    if $has_edge; then helpers+=(checklist-transfer-edge); fi
    if $has_assembly; then helpers+=(checklist-server); fi
    if $has_native_capture; then helpers+=(native-capture); fi
    if $has_assembly || $has_native_component; then features=(--features assembled-3i); fi

    create_container 6g --name "$builder" --network "$network" --cgroupns private \
        "${external_mounts[@]}" -v "$lane/server:/scratch/server" \
        -v "$lane/cargo:/scratch/cargo" \
        -v "$work:/build-run" -w /scratch/server --user "$(id -u):$(id -g)" \
        -e CARGO_HOME=/scratch/cargo -e CARGO_BUILD_JOBS=8 -e CARGO_TERM_COLOR=never \
        -e SQLX_OFFLINE=true -e RUSTUP_TOOLCHAIN=1.96.0 "$rust_image" bash -euc '
            record_build_peak() {
                local peak
                if read -r peak < /sys/fs/cgroup/memory.peak; then
                    printf "%s\n" "$peak" > /build-run/build-memory-peak
                fi
            }
            trap record_build_peak EXIT
            : > /build-run/cargo-messages.json
            while [[ $1 != -- ]]; do
                case $1 in
                    checklist) time cargo build --locked -p checklist-cli --bin checklist ;;
                    checklist-stdio-fixture)
                        time cargo build --locked -p checklist-cli-host --example checklist-stdio-fixture ;;
                    checklist-transfer-edge) time cargo build --locked -p checklist-objects --bin checklist-transfer-edge ;;
                    checklist-server) time cargo build --locked -p checklist-server --bin checklist-server ;;
                    native-capture)
                        time cargo test --locked -p checklist-cli-capture --lib --no-run --message-format=json \
                            >> /build-run/cargo-messages.json ;;
                esac
                shift
            done
            shift
            time cargo test --locked -p checklist-difftest --no-run --message-format=json "$@" \
                >> /build-run/cargo-messages.json
        ' -- "${helpers[@]}" -- "${features[@]}" "${test_flags[@]}"
    builder_started=true
    timeout -k 5 1050 docker start --attach "$builder" </dev/null &
    wait "$!" || status=$?
    if [[ -f $work/cargo-messages.json ]]; then
        stage_gate_artifacts "$status" "${#helpers[@]}" "${helpers[@]}" "${all_gates[@]}"
    elif (( status == 0 )); then
        echo 'The service-gate build produced no Cargo artifact messages.' >&2
        return 1
    fi
    if (( status != 0 )); then return "$status"; fi
    write_gate_runner
    mv "$work/cargo-messages.json" "$root/.Trash/$run/cargo-messages.json"
    touch "$shared/ready"
}

write_gate_runner() {
    cat > "$shared/artifacts/tests/run" <<'SCRIPT'
set -euo pipefail
gates=()
while [[ $1 == --test ]]; do
    gates+=("$2")
    shift 2
done
[[ $1 == -- ]]
shift
workspace=/scratch/server
target=$workspace/target
cd "$workspace/crates/checklist-difftest"
export LD_LIBRARY_PATH="$target/debug/deps:$target/debug:$(rustc --print target-libdir)${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
run_gate_binary() {
    local gate=$1
    shift
    if [[ $gate == harness ]]; then
        local -x CHECKLIST_TEST_DATABASE_URL="$CHECKLIST_GATE_DIFFERENTIAL_URL"
    fi
    if [[ $gate == native_cli ]]; then
        local status=0
        # Only the opt-in pinned cases need root. The shared-host fixture
        # uses an unprivileged peer socket in the ordinary scratch mount.
        CHECKLIST_6A_SCRATCH="$CHECKLIST_TEST_S3_SCRATCH_DIR" \
            setpriv --reuid "${CHECKLIST_GATE_USER%:*}" --regid "${CHECKLIST_GATE_USER#*:}" --clear-groups -- "$@" || status=$?
        "$@" --ignored || status=$?
        return "$status"
    fi
    if [[ -n ${CHECKLIST_GATE_USER:-} && " $CHECKLIST_GATE_ASSEMBLIES " != *" $gate "* ]]; then
        setpriv --reuid "${CHECKLIST_GATE_USER%:*}" --regid "${CHECKLIST_GATE_USER#*:}" --clear-groups -- "$@"
    else
        "$@"
    fi
}
resolve_parity_cases() {
    local gate binary source listing line case_name matches arg
    local found=' '
    local -a requested=() scope_args=()
    IFS=, read -ra requested <<< "$CHECKLIST_3I_CASES"
    # Libtest applies --exact to --skip too, so list by scope first.
    for arg; do
        if [[ $arg == --exact ]]; then break; fi
        scope_args+=("$arg")
    done
    selected=()
    for gate in "${gates[@]}"; do
        IFS=$'\t' read -r binary source < "/gate-tests/$gate"
        listing=$(run_gate_binary "$gate" "$target/$binary" --list --format terse "${scope_args[@]}") || return
        matches=false
        while IFS= read -r line; do
            [[ $line == *": test" ]] || continue
            case_name=${line%: test}
            [[ ,$CHECKLIST_3I_CASES, == *",$case_name,"* ]] || continue
            if [[ $found == *" $case_name "* ]]; then
                echo "Duplicate exact parity case: $case_name" >&2
                return 2
            fi
            found+="$case_name "
            matches=true
        done <<< "$listing"
        if $matches; then selected+=("$gate"); fi
    done
    for case_name in "${requested[@]}"; do
        if [[ $found != *" $case_name "* ]]; then
            echo "No exact parity case matches: $case_name" >&2
            return 2
        fi
    done
}
if [[ -n ${CHECKLIST_3I_CASES:-} && ${gates[0]} == parity_* ]]; then
    resolve_parity_cases "$@"
    gates=("${selected[@]}")
fi
failed=()
for gate in "${gates[@]}"; do
    IFS=$'\t' read -r binary source < "/gate-tests/$gate"
    printf '     Running %s (target/%s)\n' "$source" "$binary" >&2
    run_gate_binary "$gate" "$target/$binary" "$@" || failed+=("$gate")
done
if (( ${#failed[@]} )); then
    if (( ${#gates[@]} == 1 )); then
        printf 'error: test failed, to rerun pass `-p checklist-difftest --test %s`\n' "${failed[0]}" >&2
    else
        printf 'error: %s target(s) failed:\n' "${#failed[@]}" >&2
        printf '    `-p checklist-difftest --test %s`\n' "${failed[@]}" >&2
    fi
    exit 101
fi
SCRIPT
}

stage_gate_artifacts() {
    python3 - "$lane/server/target" "$shared/artifacts" "$work/cargo-messages.json" "$@" <<'PY'
import json
from pathlib import Path
import shutil
import sys

target, artifacts, messages = map(Path, sys.argv[1:4])
status, helper_count = map(int, sys.argv[4:6])
helpers = sys.argv[6:6 + helper_count]
selected = set(sys.argv[6 + helper_count:])
container_target = Path("/scratch/server/target")
package = Path("/scratch/server/crates/checklist-difftest")
tests = {}
capture_required = "native-capture" in helpers
capture = None
binaries = {Path("debug") / name for name in helpers if name not in ("native-capture", "checklist-stdio-fixture")}
if "checklist-stdio-fixture" in helpers:
    binaries.add(Path("debug/examples/checklist-stdio-fixture"))
with messages.open() as stream:
    for line in stream:
        message = json.loads(line)
        if message["reason"] == "compiler-message":
            print(message["message"].get("rendered") or "", end="", file=sys.stderr)
        if status or message["reason"] != "compiler-artifact" or not message.get("executable"):
            continue
        artifact = message["target"]
        if (capture_required and artifact["kind"] == ["lib"]
                and artifact["name"] == "checklist_cli_capture" and message.get("profile", {}).get("test")):
            if capture is not None:
                sys.exit("Duplicate native capture fixture executable")
            capture = Path(message["executable"]).relative_to(container_target)
            binaries.add(capture)
        if artifact["kind"] == ["test"] and artifact["name"] in selected:
            binary = Path(message["executable"]).relative_to(container_target)
            source = Path(artifact["src_path"]).relative_to(package)
            if artifact["name"] in tests:
                sys.exit(f"Duplicate executable for service gate {artifact['name']}")
            tests[artifact["name"]] = binary, source
            binaries.add(binary)
        elif artifact["kind"] == ["bin"] and artifact["name"] == "checklist-difftest":
            binaries.add(Path(message["executable"]).relative_to(container_target))
if status:
    sys.exit(0)
if tests.keys() != selected:
    sys.exit(f"Missing service gate executables: {', '.join(sorted(selected - tests.keys()))}")
if capture_required and capture is None:
    sys.exit("Missing native capture fixture executable")
for binary in binaries:
    destination = artifacts / "target" / binary
    destination.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(target / binary, destination)
(artifacts / "tests").mkdir()
for name, (binary, source) in tests.items():
    (artifacts / "tests" / name).write_text(f"{binary}\t{source}\n")
if capture is not None:
    (artifacts / "tests" / "native-capture").write_text(f"{capture}\n")
PY
}

root=$1
run=$2
shared=$3
role=$4
shift 4
work=$root/runs/$run
gates=()
while [[ $1 != -- ]]; do gates+=("$1"); shift; done
shift
all_gates=("$@")
set -- "${gates[@]}"
name=checklist-gates-$run
pg=$name-pg
garage=$name-garage
cargo=$name-cargo
network=$name-net
slots=${CHECKLIST_SERVICE_GATE_SLOTS:-3}
lease_wait=${CHECKLIST_SERVICE_GATE_LEASE_WAIT_SECONDS:-10}
slot=0

started=$SECONDS
creating=
pg_tools=
memory_services=()
cargo_started=false
builder_started=false
until_ready() {
    local end=$((SECONDS + $1))
    shift
    until "$@"; do
        if (( SECONDS >= end )); then return 1; fi
        sleep 1
    done
}
create_resource() {
    creating=$1
    shift
    # timeout runs the Docker client in a separate process group. A terminal
    # interrupt can reach our wait without interrupting a create request.
    timeout -k 2 30 docker "$@" </dev/null >/dev/null &
    wait "$!" || return
    creating=
}
create_container() {
    local memory=$1
    shift
    create_resource container create --rm --pull never \
        --memory "$memory" --memory-swap "$memory" \
        --label org.checklist.test=1 \
        --label "com.docker.compose.project=$name" \
        --label "checklist.service-gates.run=$name" \
        --label "checklist.service-gates.slot=$slot" "$@"
}
remove_containers() {
    timeout -k 1 4 docker stop -t 2 "$@" >/dev/null 2>&1 || true
    # Auto-remove handles started containers. Remove any remaining stopped
    # containers and let Docker remove their anonymous volumes.
    timeout -k 1 3 docker container rm --volumes "$@" >/dev/null 2>&1 || true
}
containers_removed() {
    local remaining
    local -a containers
    remaining=$(timeout -k 1 3 docker ps -aq --no-trunc \
        --filter "label=checklist.service-gates.run=$name") || return 1
    [[ -n $remaining ]] || return 0
    read -r -a containers <<< "${remaining//$'\n'/ }"
    remove_containers "${containers[@]}"
    return 1
}
network_removed() {
    local remaining
    local -a networks
    remaining=$(timeout -k 1 3 docker network ls -q --no-trunc \
        --filter "label=checklist.service-gates.run=$name") || return 1
    [[ -n $remaining ]] || return 0
    read -r -a networks <<< "${remaining//$'\n'/ }"
    timeout -k 1 3 docker network rm "${networks[@]}" >/dev/null 2>&1 || true
    return 1
}
container_memory_path() {
    local pid group
    pid=$(timeout -k 1 3 docker inspect --type container --format '{{.State.Pid}}' "$1") || return 1
    [[ $pid =~ ^[1-9][0-9]*$ ]] || return 1
    # Nalgrove uses cgroup v2. Read Docker's cgroup without changing host settings.
    IFS=: read -r _ _ group < "/proc/$pid/cgroup" || return 1
    printf '/sys/fs/cgroup%s\n' "$group"
}
container_peak() {
    local group
    group=$(container_memory_path "$1") || return 1
    cat "$group/memory.peak"
}
report_postgres_memory() {
    local group usage oom_kill
    if group=$(container_memory_path "$pg" 2>/dev/null) &&
        read -r usage < "$group/memory.current" &&
        oom_kill=$(awk '$1 == "oom_kill" { print $2 }' "$group/memory.events") &&
        [[ $usage =~ ^[0-9]+$ && $oom_kill =~ ^[0-9]+$ ]]; then
        echo "PostgreSQL cgroup memory: $usage bytes current; $oom_kill OOM kills."
    else
        echo 'PostgreSQL cgroup memory.current or oom_kill reading unavailable.'
    fi
}
report_memory() {
    local service bytes total=0 missing=0
    for service in ${memory_services[@]+"${memory_services[@]}"}; do
        if bytes=$(container_peak "$service" 2>/dev/null) && [[ $bytes =~ ^[0-9]+$ ]]; then
            total=$((total + bytes))
        else
            missing=$((missing + 1))
        fi
    done
    if $cargo_started; then
        if { read -r bytes < "$work/cargo-memory-peak" ||
            bytes=$(container_peak "$cargo"); } 2>/dev/null && [[ $bytes =~ ^[0-9]+$ ]]; then
            total=$((total + bytes))
        else
            missing=$((missing + 1))
        fi
    fi
    if ${builder_started:-false}; then
        if { read -r bytes < "$work/build-memory-peak" ||
            bytes=$(container_peak "$name-build"); } 2>/dev/null && [[ $bytes =~ ^[0-9]+$ ]]; then
            if (( bytes > total )); then total=$bytes; fi
        else
            missing=$((missing + 1))
        fi
    fi
    echo "Service gate slot $slot peak memory: $total bytes (sum of container peaks; $missing unavailable)."
}
cleanup() {
    local status=$? pending launch_verified=true
    trap - EXIT
    trap '' HUP INT TERM
    if [[ -n $creating ]]; then
        # Read Bash's job PID even if the trap ran before the main wait. It
        # can be unset if the signal arrived before the first create forked.
        set +u
        pending=$!
        set -u
        if [[ -n $pending ]] && ! wait "$pending"; then
            echo "Could not verify $creating creation for $name." >&2
            launch_verified=false
        fi
    fi
    report_memory || true
    if [[ -n ${pgdata:-} ]]; then report_postgres_memory || true; fi
    if until_ready 10 containers_removed && $launch_verified; then
        if [[ -n $pg_tools && -d $pg_tools ]] &&
            ! mv "$pg_tools" "$root/.Trash/$run/pg19"; then
            echo 'Could not retire the disposable PostgreSQL tool directory.' >&2
            status=1
        fi
        if [[ -n ${pgdata:-} ]] && ! mv "$pgdata" "$root/.Trash/$run/pgdata"; then
            echo 'Could not retire disposable PostgreSQL data.' >&2
            status=1
        fi
        echo 'Disposable containers removed.'
        if until_ready 10 network_removed; then
            echo 'Disposable network removed.'
        else
            echo "Could not verify network cleanup for $name." >&2
            status=1
        fi
    else
        echo "Could not verify container cleanup for $name." >&2
        status=1
    fi
    if ! timeout -k 2 20 docker compose -p "$name" -f - down -v --remove-orphans \
        <<< 'services: {cleanup: {image: scratch}}'; then
        echo "Could not confirm disposable volume cleanup for $name." >&2
        status=1
    fi
    echo "Nalgrove service gates and cleanup: $((SECONDS - started))s"
    exit "$status"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
trap 'exit 129' HUP

# Use one subnet from the benchmark range per slot. Recover old gate resources
# under the lease. Use mounts, subnets and namespace sharing to check for
# conflicts, and labels to determine what can be removed.
slot_resources() {
    python3 - "$slot" "$lane" "$subnet" "$name" <<'PY'
from datetime import datetime, timedelta, timezone
import json
import subprocess
import sys

slot, lane, subnet, current_run = sys.argv[1:]
run_label = "checklist.service-gates.run"
slot_label = "checklist.service-gates.slot"
labels = f'{{{{json (index .Labels "{run_label}")}}}},{{{{json (index .Labels "{slot_label}")}}}}'
test = '{{json (index .Labels "org.checklist.test")}}'
cutoff = datetime.now(timezone.utc) - timedelta(hours=1)


def is_old(timestamp):
    return bool(timestamp) and datetime.fromisoformat(timestamp).astimezone(timezone.utc) < cutoff


def stale(run, owner_slot, marked, created):
    return (run and run.startswith("checklist-gates-") and run != current_run
            and owner_slot in (None, "", slot) and marked == "1" and is_old(created))


def docker(*args):
    return subprocess.check_output(["timeout", "-k", "1", "3", "docker", *args], text=True).splitlines()


def inspect(kind, ids, fields):
    if not ids:
        return []
    rows = [json.loads(row) for row in docker(kind, "inspect", "--format", f"[{fields}]", *sorted(ids))]
    if sorted(row[0] for row in rows) != sorted(ids):
        raise ValueError(f"incomplete {kind} inspection")
    # Docker need not return objects, mounts or bridge endpoints in a stable order.
    return sorted([sorted(set(value) - {None}) if isinstance(value, list) else value
                   for value in row] for row in rows)


def stable_inventory():
    queries = (
        ("network", ("network", "ls", "-q", "--no-trunc"),
         '{{json .Id}},{{json .Name}},' + labels +
         ',[{{range .IPAM.Config}}{{json .Subnet}},{{end}}null],' + test + ',{{json .Created}}'),
        ("container", ("ps", "-aq", "--no-trunc"),
         '{{json .Id}},{{json .Name}},' + labels.replace(".Labels", ".Config.Labels") +
         ',{{json .HostConfig.NetworkMode}},'
         '[{{range .Mounts}}{{if eq .Type "bind"}}{{json .Source}},{{end}}{{end}}null],'
         '[{{range $name, $_ := .NetworkSettings.Networks}}{{json $name}},{{end}}null],'
         + test.replace(".Labels", ".Config.Labels") +
         ',{{json .Created}},{{json .State.Status}},{{json .State.FinishedAt}}'),
    )
    previous = None
    failed = {}
    for _ in range(4):
        listings = {kind: set(docker(*listing)) for kind, listing, _ in queries}
        for kind, ids in failed.items():
            if not ids - listings[kind]:
                raise ValueError(f"{kind} inspection failed without a listed ID disappearing")

        inventory = []
        failed = {}
        for kind, _, fields in queries:
            try:
                inventory.append(inspect(kind, listings[kind], fields))
            except subprocess.CalledProcessError:
                failed[kind] = listings[kind]
        if failed:
            previous = None
        elif inventory == previous:
            return inventory
        else:
            previous = inventory
    raise ValueError("inventory did not stabilize after 4 rounds")


try:
    networks, containers = stable_inventory()
except (subprocess.CalledProcessError, ValueError) as error:
    print(f"Skipping service gate slot {slot}: {error}.", file=sys.stderr)
    sys.exit(2)

slot_networks = [row for row in networks if row[3] == slot or (row[2] and not row[3] and subnet in row[4])]
bridge_names = {row[1] for row in slot_networks}
stale_runs = {row[2] for row in slot_networks if row[2]}

def warm_mount(source):
    source = source.rstrip("/") + "/"
    return any(source.startswith(path) or path.startswith(source)
               for path in (lane + "/server/", lane + "/cargo/"))


users = {cid for cid, _, run, label, mode, mounts, bridges, *_ in containers
         if label == slot or run in stale_runs or
         any(warm_mount(source) for source in mounts if source) or
         mode in bridge_names or bridge_names.intersection(bridges)}
stale_runs.update(run for cid, _, run, _, _, _, _, *_ in containers if cid in users and run)
users.update(cid for cid, _, run, _, _, _, _, *_ in containers if run in stale_runs)
for _ in containers:
    owners = [c for c in containers if c[0] in users]
    dependents = {cid for cid, _, _, _, mode, _, _, *_ in containers if mode.startswith("container:")
                  and any(mode[10:] and (owner[0].startswith(mode[10:]) or owner[1][1:] == mode[10:])
                          for owner in owners)}
    if dependents <= users:
        break
    users.update(dependents)

def stale_container(row):
    _, _, run, owner_slot, _, _, _, marked, created, status, finished = row
    return (stale(run, owner_slot, marked, created) and status in {"created", "exited", "dead"}
            and (not finished or finished.startswith("0001-") or is_old(finished)))


# The lease fences this slot. Unknown, running or young resources block reuse.
if any(row[0] in users and not stale_container(row) for row in containers):
    sys.exit(2)
if any(not stale(run, label, marked, created)
       for _, _, run, label, _, marked, created in slot_networks):
    sys.exit(2)
for cid in sorted(users):
    print("container", cid)
for nid, *_ in slot_networks:
    print("network", nid)
PY
}
slot_reclaimed() {
    local resources kind id
    local -a containers=() networks=()
    resources=$(slot_resources) || return "$?"
    [[ -n $resources ]] || return 0
    if [[ ${role:-single} == audit ]]; then return 2; fi
    while read -r kind id; do
        case $kind in
            container) containers+=("$id") ;;
            network) networks+=("$id") ;;
        esac
    done <<< "$resources"
    if (( ${#containers[@]} )); then
        timeout -k 1 3 docker container rm --volumes "${containers[@]}" >/dev/null 2>&1 || true
    elif (( ${#networks[@]} )); then
        timeout -k 1 3 docker network rm "${networks[@]}" >/dev/null 2>&1 || true
    fi
    return 1
}
reserve_slot() {
    local deadline=$((SECONDS + 10)) status
    subnet=198.19.255.$((8 * (slot - 1)))/29
    until slot_reclaimed; do
        status=$?
        if (( status == 2 )); then return 1; fi
        if (( SECONDS >= deadline )); then
            echo "Could not verify stale resource cleanup for service gate slot $slot." >&2
            return 1
        fi
        sleep 1
    done
    if create_resource network network create --driver bridge --subnet "$subnet" \
        --label org.checklist.test=1 \
        --label "com.docker.compose.project=$name" \
        --label "checklist.service-gates.run=$name" \
        --label "checklist.service-gates.slot=$slot" "$network"; then
        return 0
    fi
    echo "Could not reserve the bridge for service gate slot $slot." >&2
    if ! { until_ready 10 containers_removed && until_ready 10 network_removed; }; then
        echo "Could not verify network cleanup after allocation failed for $name." >&2
    fi
    creating=
    return 1
}

# Keep slot 1 on the original workspace and lease, including during rollout.
acquire_slot() {
    local deadline=$((SECONDS + lease_wait)) status busy waiting=false
    local -a unusable=()
    while :; do
        busy=false
        for ((slot=1; slot<=slots; slot++)); do
            [[ -z ${unusable[slot]:-} ]] || continue
            lane=$root
            if (( slot > 1 )); then
                lane=$root/slots/$slot
                mkdir -p "$lane" || return
            fi
            exec 9<>"$lane/lease" || return
            if flock -n -E 75 9; then
                if reserve_slot; then return 0; fi
                unusable[slot]=1
            else
                status=$?
                if (( status != 75 )); then return "$status"; fi
                busy=true
            fi
            exec 9>&-
        done
        if ! $busy; then
            echo 'No usable service-gate slot.' >&2
            return 1
        fi
        if (( SECONDS >= deadline )); then
            if [[ ${role:-single} == test ]]; then return 75; fi
            echo 'Another service-gate run owns the warm workspace.' >&2
            return 1
        fi
        if ! $waiting; then
            if (( ${#unusable[@]} )); then
                echo "The remaining service-gate slots are busy; waiting up to ${lease_wait}s."
            else
                echo "All $slots service-gate slots are busy; waiting up to ${lease_wait}s."
            fi
            waiting=true
        fi
        sleep 1
    done
}

retire_slot_containers() {
    local id row state created finished cutoff
    local template='{{.State.Status}}|{{.Created}}|{{.State.FinishedAt}}'
    cutoff=$(date -u +%s) || return
    cutoff=$((cutoff - 3600))
    for id; do
        row=$(timeout -k 1 3 docker container inspect --format "$template" "$id") || continue
        IFS='|' read -r state created finished <<< "$row"
        [[ $state == created || $state == exited || $state == dead ]] || continue
        [[ -n $created && -n $finished ]] || continue
        created=$(date -u -d "$created" +%s) || continue
        (( created < cutoff )) || continue
        if [[ $finished != 0001-* ]]; then
            finished=$(date -u -d "$finished" +%s) || continue
            (( finished < cutoff )) || continue
        fi
        timeout -k 1 3 docker container rm --volumes "$id" || true
    done
}

retire_stopped_containers() {
    local inventory id container run_label slot_label state extra
    local candidate_slot lease parent_name=checklist-gates-${shared##*/}
    local run_pattern='^checklist-gates-[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}(-[1-4](-retry)?)?$'
    local row='{{.ID}}|{{.Names}}|{{.Label "checklist.service-gates.run"}}'
    local -a by_slot=() ids=()
    row+='|{{.Label "checklist.service-gates.slot"}}|{{.State}}'
    inventory=$(timeout -k 1 3 docker ps -a --no-trunc \
        --filter 'label=checklist.service-gates.run' --filter 'label=org.checklist.test=1' \
        --filter status=created --filter status=exited --filter status=dead \
        --format "$row") || return 0
    while IFS='|' read -r id container run_label slot_label state extra; do
        [[ $id =~ ^[0-9a-f]{64}$ && -z $extra && $run_label =~ $run_pattern ]] || continue
        [[ $container == "$run_label"-* && $run_label != "$name" &&
            $run_label != "$parent_name" && $run_label != "$parent_name"-* ]] || continue
        [[ $state == created || $state == exited || $state == dead ]] || continue
        # Legacy slot-1 resources without a slot label use the mount and
        # network checks in slot_resources, under the original lease.
        [[ $slot_label =~ ^[1-4]$ ]] || continue
        by_slot[slot_label]="${by_slot[slot_label]:-} $id"
    done <<< "$inventory"
    for candidate_slot in "${!by_slot[@]}"; do
        lease=$root/lease
        if (( candidate_slot > 1 )); then lease=$root/slots/$candidate_slot/lease; fi
        [[ -f $lease ]] || continue
        read -r -a ids <<< "${by_slot[candidate_slot]}"
        # Hold this slot's lease for removal. Non-force removal refuses
        # containers that started after the inventory.
        (flock -n 8 && retire_slot_containers "${ids[@]}") \
            8<"$lease" >/dev/null 2>&1 || true
    done
}

if [[ $role != audit ]]; then retire_stopped_containers; fi
lease_started=$SECONDS
acquire_slot || {
    status=$?
    trap - EXIT
    exit "$status"
}
echo "Service gate slot $slot acquired after $((SECONDS - lease_started))s (run $run)."
started=$SECONDS

mkdir -p "$lane/server" "$lane/server/target" "$lane/cargo" "$root/.Trash/$run"
# Preserve unchanged source mtimes and move obsolete files out of the snapshot
# without deleting them. Cargo always sees this checkout at /scratch/server.
python3 - "$lane" "$shared/source.tar" "$work" "$root/.Trash/$run" <<'PY'
from pathlib import Path, PurePosixPath
from hashlib import sha256
import json
import os
import sys
import tarfile

root, archive, work, trash = map(Path, sys.argv[1:])
manifest = root / "source-files"
incoming = set()
references = {"reference/manifest.json", "reference/3A-result.json", "reference/catalog.json"}
source = ("server/", "quality/", "apps/macos/Sources/", "apps/macos/Tests/",
          "Sources/", "Tests/", "Packages/ChecklistShared/")
audit_files = {"docs/server/architecture.md", "apps/macos/Package.swift", "Package.swift", "Package.resolved"}
reserved = {"cargo", "runs", "slots", "lease", ".Trash", "source-files", "reference", ".git"}
quality = archive.with_name("quality.tar")
marker = ".gate-build-inputs.json"

with tarfile.open(quality) as snapshot:
    markers = [member for member in snapshot if member.name == marker and member.isfile()]
    if len(markers) != 1:
        sys.exit("Missing or duplicate service-gate build-input manifest")
    external = json.load(snapshot.extractfile(markers[0]))
    if not isinstance(external, dict):
        sys.exit("Invalid service-gate build-input manifest")
    for name, expected in external.items():
        path = PurePosixPath(name)
        if (not path.parts or path.is_absolute() or path.as_posix() != name or ".." in path.parts
                or path.parts[0] in reserved or path.parts[0] == "server"):
            sys.exit(f"Invalid external Rust build input {name}")
        try:
            member = snapshot.getmember(name)
        except KeyError:
            sys.exit(f"Missing Rust build input {name} in service-gate upload")
        if not member.isfile() or sha256(snapshot.extractfile(member).read()).hexdigest() != expected:
            sys.exit(f"Invalid Rust build input {name} in service-gate upload")

def archive_members():
    for bundle in (archive, quality):
        with tarfile.open(bundle) as snapshot:
            for member in snapshot:
                if bundle == quality and member.name == marker:
                    continue
                yield snapshot, member

def retire_empty_folders(scope):
    if scope.is_symlink():
        return
    directories = []
    for folder, children, files in os.walk(scope):
        path = Path(folder)
        directories.append((path, children.copy(), files))
        if path == root / "server" and "target" in children:
            children.remove("target")
    empty = set()
    for folder, children, files in reversed(directories):
        if not files and all(folder / child in empty for child in children):
            empty.add(folder)
    for folder in empty:
        if folder.parent not in empty:
            destination = trash / "empty-source-folders" / folder.relative_to(root)
            destination.parent.mkdir(parents=True, exist_ok=True)
            folder.rename(destination)

for snapshot, member in archive_members():
    if member.name in references and member.isfile():
        destination = work / member.name
        destination.parent.mkdir(exist_ok=True)
        with destination.open("xb") as output:
            output.write(snapshot.extractfile(member).read())
        continue
    path = PurePosixPath(member.name)
    name = path.as_posix()
    if (not member.isfile() or path.is_absolute() or ".." in path.parts
            or member.name != name or not (name.startswith(source) or name in audit_files or name in external)
            or name.startswith("server/target/") or name in incoming):
        raise ValueError("unexpected service-gate source entry")
    incoming.add(name)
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
for scope in source:
    retire_empty_folders(root / scope)
manifest.write_text("".join(f"{name}\n" for name in sorted(incoming)))
if work == archive.parent:
    for bundle in (archive, quality):
        bundle.rename(trash / bundle.name)
PY
external_mounts=()
while IFS= read -r top; do
    external_mounts+=(-v "$lane/$top:/scratch/$top:ro")
done < <(cut -d / -f 1 "$lane/source-files" | sort -u | awk '$0 != "server"')
echo "Service gate slot $slot synchronized source (run $run)."

configure_gates() {
has_s3=false
has_db=false
has_client=false
has_stdio_fixture=false
has_assembly=false
has_edge=false
has_pg_tools=false
has_recovery_probe=false
has_move_import=false
has_server_base=false
has_native_cli=false
has_native_desktop=false
has_native_capture=false
has_native_component=false
test_flags=()
root_gates=()
for gate; do
    case $gate in
        catalog|catalog_scoped) has_assembly=true; has_s3=true; has_db=true; has_client=true ;;
        harness) has_db=true ;;
        scenarios) has_assembly=true; has_s3=true; has_db=true; has_client=true; has_pg_tools=true; has_move_import=true; has_native_capture=true ;;
        parity_projects) has_assembly=true; has_s3=true; has_db=true ;;
        parity_communication|parity_media|parity_storage|parity_storage_access|parity_streams|parity_workflow) has_assembly=true; has_s3=true; has_db=true; has_recovery_probe=true ;;
        s3_backend) has_s3=true; has_db=true; has_edge=true ;;
        object_lifecycle|object_retention|media_intake) has_s3=true; has_db=true ;;
        activity|authority|communication|identity|media_authoring|media_decisions|media_decisions_terminal|owner_agents|owner_inbox|owner_slice|project_transfer|projects|retention_records|backup_records|review|store_admission|triages) has_db=true ;;
        native_cli)
            has_assembly=true; has_s3=true; has_db=true; has_client=true; has_native_cli=true ;;
        native_capture) has_s3=true; has_db=true; has_client=true; has_native_capture=true; has_native_component=true ;;
        native_desktop)
            has_db=true; has_client=true; has_native_desktop=true; has_native_component=true ;;
        native_handoff|native_t3) has_db=true; has_native_component=true ;;
        client_protocol) has_client=true; has_stdio_fixture=true ;;
        move_export) has_client=true ;;
        server_base) has_server_base=true ;;
        move_import|move_verify) has_s3=true; has_db=true; has_client=true; has_move_import=true ;;
        *) echo "Unknown service gate: $gate" >&2; exit 2 ;;
    esac
    case $gate in
        parity_communication|parity_media|parity_storage|parity_storage_access|parity_streams|parity_workflow|object_retention) has_pg_tools=true ;;
    esac
    case $gate in
        catalog|catalog_scoped|scenarios|parity_*|native_cli|native_desktop) root_gates+=("$gate") ;;
    esac
    test_flags+=(--test "$gate")
done
}
configure_gates "$@"

# These images are already cached on Nalgrove. Pull only a missing image.
ensure_image() {
    timeout 10 docker image inspect "$1" >/dev/null 2>&1 ||
        timeout 180 docker pull "$1" >/dev/null
}
pg_image=postgres:19.0-alpine
garage_image=dxflrs/garage:v2.6.0
rust_image=rust:1.96.0-bookworm
ensure_image "$rust_image"
if [[ $role == build ]]; then configure_gates "${all_gates[@]}"; fi
if [[ $role != test ]]; then check_gate_quality; fi
if [[ $role == audit ]]; then exit 0; fi
if [[ $role == build ]]; then
    build_selected_gates
    configure_gates "$@"
fi
if $has_db; then ensure_image "$pg_image"; fi
if $has_s3; then
    ensure_image "$garage_image"
    garage_image_id=$(timeout 10 docker image inspect --format '{{.Id}}' "$garage_image")
    [[ $garage_image_id =~ ^sha256:[0-9a-f]{64}$ ]]
fi

# The test processes and both services share private loopback. Cargo can
# reach the crate registry over the bridge, but no fixture port is published.
fixture_network=$network
pg_port=$((20000 + 3 * (slot - 1)))
s3_port=$((pg_port + 1))
rpc_port=$((pg_port + 2))
echo "Service gate slot $slot loopback ports: PostgreSQL $pg_port, S3 $s3_port, Garage RPC $rpc_port."

cargo_env=(
    -e CARGO_HOME=/scratch/cargo -e CARGO_BUILD_JOBS=8 -e CARGO_TERM_COLOR=never
    -e SQLX_OFFLINE=true -e RUSTUP_TOOLCHAIN=1.96.0
)
if [[ -n ${CHECKLIST_3I_PARITY_SCOPE:-} ]]; then
    cargo_env+=(-e "CHECKLIST_3I_PARITY_SCOPE=$CHECKLIST_3I_PARITY_SCOPE")
fi
if [[ -n ${CHECKLIST_3I_CASES:-} ]]; then
    cargo_env+=(-e "CHECKLIST_3I_CASES=$CHECKLIST_3I_CASES")
fi
if [[ -f $work/reference/manifest.json ]]; then
    cargo_env+=(
        -e "CHECKLIST_3I_CANDIDATE=$CHECKLIST_3I_CANDIDATE"
        -e "CHECKLIST_3I_REFERENCE_DIR=/scratch/runs/$run/reference"
        -e CHECKLIST_3I_REQUIRE_REFERENCE=1
    )
fi
cargo_mounts=()
gate_options=()
fixture_scratch=/gate-run
if $has_native_cli; then fixture_scratch=/gate-scratch; fi
if [[ $role != single ]]; then
    cargo_env+=(-e CHECKLIST_GATE_PREBUILT=1)
    cargo_mounts+=(-v "$shared/artifacts/tests:/gate-tests:ro")
fi
if [[ $role == test ]]; then
    # Keep copied files out of the slot's warm Cargo target directory.
    cargo_mounts+=(-v "$lane/server:/scratch/server:ro")
    cargo_mounts+=(-v "$shared/artifacts/target:/scratch/server/target:ro")
    if $has_server_base; then
        cargo_env+=(-e "CHECKLIST_SERVER_BASE_WORK=$fixture_scratch/server-base-fixtures")
    fi
else
    cargo_mounts+=(-v "$lane/server:/scratch/server")
fi
if $has_recovery_probe; then
    cargo_mounts+=(--tmpfs /run/checklist-recovery:mode=0700,uid=0,gid=0)
fi

if $has_db; then
    mkdir -m 0755 "$work/pgdata"
    pgdata=$work/pgdata
    create_container 4096m --name "$pg" --network "$network" \
        --tmpfs /var/lib/postgresql -v "$pgdata:/fixture-pg" -e PGDATA=/fixture-pg/data \
        -e POSTGRES_HOST_AUTH_METHOD=trust \
        -e POSTGRES_DB=checklist_2b "$pg_image" -c listen_addresses=127.0.0.1 -p "$pg_port"
    timeout -k 2 30 docker start "$pg" >/dev/null
    memory_services+=("$pg")
    fixture_network=container:$pg

    # Check the final PostgreSQL listener from inside its own container, after the
    # entrypoint's socket-only initialization server has stopped.
    until_ready 30 timeout 3 docker exec "$pg" pg_isready -q -h 127.0.0.1 -p "$pg_port" -U postgres -d checklist_2b ||
        { echo 'PostgreSQL readiness timed out.' >&2; exit 1; }
    version=$(timeout 10 docker exec "$pg" psql -h 127.0.0.1 -p "$pg_port" \
        -U postgres -d checklist_2b -XAtc 'SHOW server_version_num')
    [[ $version == 19???? ]]
    echo "PostgreSQL server_version_num: $version"
    cargo_env+=(-e "CHECKLIST_TEST_DATABASE_URL=postgresql://postgres@127.0.0.1:$pg_port/checklist_2b?sslmode=disable")
    if [[ " $* " == *" harness "* ]]; then
        timeout 10 docker exec "$pg" psql -h 127.0.0.1 -p "$pg_port" \
            -U postgres -d checklist_2b -v ON_ERROR_STOP=1 -qc 'CREATE DATABASE differential'
        cargo_env+=(-e "CHECKLIST_GATE_DIFFERENTIAL_URL=postgresql://postgres@127.0.0.1:$pg_port/differential?sslmode=disable")
    fi
fi

if $has_pg_tools; then
    # Use the same PostgreSQL build as the disposable database. Give its
    # Alpine binaries their own loader and libraries inside the Debian runner.
    pg_tools="$work/pg19"
    mkdir -p "$pg_tools/bin"
    timeout -k 2 15 docker exec "$pg" sh -ec '
        dump=$(command -v pg_dump)
        restore=$(command -v pg_restore)
        { printf "%s\n" "$dump" "$restore"; ldd "$dump"; ldd "$restore"; } |
            awk '"'"'$1 ~ /^\// { print substr($1,2) }
                $2 == "=>" && $3 ~ /^\// { print substr($3,2) }'"'"' |
            sort -u | tar -C / -chf - -T -
    ' | tar -xf - -C "$pg_tools"
    loaders=("$pg_tools"/lib/ld-musl-*.so.1)
    [[ ${#loaders[@]} == 1 && -f ${loaders[0]} ]]
    loader=${loaders[0]##*/}
    for utility in pg_dump pg_restore; do
        tool=$(timeout 5 docker exec "$pg" sh -c 'command -v "$1"' -- "$utility")
        [[ $tool == /* && -f $pg_tools$tool ]]
        cat > "$pg_tools/bin/$utility" <<SCRIPT
#!/bin/sh
exec /pg19/lib/$loader --library-path /pg19/lib:/pg19/usr/lib:/pg19/usr/local/lib /pg19$tool "\$@"
SCRIPT
        chmod 700 "$pg_tools/bin/$utility"
    done
    cargo_mounts+=(-v "$pg_tools:/pg19:ro")
    cargo_env+=(-e CHECKLIST_4B_PG_TOOLS=/pg19/bin)
fi

if $has_client; then
    cargo_env+=(-e CHECKLIST_5B_SHIM=/scratch/server/target/debug/checklist)
fi
if $has_stdio_fixture; then
    cargo_env+=(-e CHECKLIST_5B_TEST_SHIM=/scratch/server/target/debug/examples/checklist-stdio-fixture)
fi

gate_user=$(id -u):$(id -g)
if [[ -n ${root_gates[*]-} ]]; then
    [[ $role != single ]] || { echo 'Private root fixtures require prebuilt tests.' >&2; exit 2; }
    cargo_env+=(-e "CHECKLIST_GATE_USER=$gate_user" -e "CHECKLIST_GATE_ASSEMBLIES=${root_gates[*]}")
    gate_user=0:0
fi
if $has_native_cli || $has_native_desktop; then
    gate_options+=(--cap-add SYS_PTRACE)
fi
if $has_native_cli; then
    # The pinned binaries and copied shim execute from protected root scratch.
    # Ordinary fixtures in the same worker have their own writable tmpfs.
    gate_options+=(--security-opt writable-cgroups=true --tmpfs /gate-run:exec,mode=0755,uid=0,gid=0)
    gate_options+=(--tmpfs "$fixture_scratch:mode=0700,uid=$(id -u),gid=$(id -g)")
else
    gate_options+=(--tmpfs /gate-run)
fi
if $has_assembly; then
    cargo_mounts+=(--tmpfs /run/checklist-transfer-qualification:mode=0755,uid=0,gid=0)
    cargo_env+=(
        -e CHECKLIST_3I_SERVER=/scratch/server/target/debug/checklist-server
        -e CHECKLIST_3I_SCRATCH=/gate-run
        -e CHECKLIST_3I_S3_ACCESS_FILE=/gate-run/s3-access
        -e CHECKLIST_3I_S3_SECRET_FILE=/gate-run/s3-secret
        -e "CHECKLIST_3I_GARAGE_IMAGE_ID=$garage_image_id"
        -e "CHECKLIST_3I_GARAGE_CONFIG=/scratch/runs/$run/garage.toml"
    )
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
        512m --name "$garage" --network "$fixture_network" --tmpfs /var/lib/garage \
        -e GARAGE_RPC_SECRET -e RUST_LOG=off \
        -v "$work/garage.toml:/etc/garage.toml:ro" "$garage_image_id" /garage server
    timeout -k 2 30 docker start "$garage" >/dev/null
    memory_services+=("$garage")
    garage_cli() { timeout 10 docker exec "$garage" /garage "$@"; }
    until_ready 30 timeout 3 docker exec "$garage" /garage status >/dev/null 2>&1 ||
        { echo 'Garage readiness timed out.' >&2; exit 1; }
    node=$(garage_cli node id -q)
    garage_cli layout assign -z test -c 1G "${node%%@*}" >/dev/null 2>&1
    garage_cli layout apply --version 1 >/dev/null 2>&1

    suite="$lane/server/crates/checklist-transfer-edge/src/transfer_edge/qualification/mod.rs"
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
        -e "CHECKLIST_TEST_S3_SCRATCH_DIR=$fixture_scratch"
    )
    if $has_move_import; then
        cargo_env+=(
            -e "CHECKLIST_7AB_S3_ACCESS=$key"
            -e "CHECKLIST_7AB_S3_SECRET=$secret"
            -e "CHECKLIST_7AB_S3_BUCKET=$(fixture_constant MANAGED)"
        )
    fi
fi
if $has_native_cli; then
    cargo_env+=(-e CHECKLIST_6A_SCRATCH=/gate-run)
fi
if $has_native_capture; then
    cargo_env+=(-e "CHECKLIST_6D_SCRATCH=$fixture_scratch")
fi
if $has_native_component; then
    cargo_env+=(-e CHECKLIST_3I_NATIVE_COMPONENT=1)
fi
if $has_edge; then
    cargo_env+=(-e CHECKLIST_TEST_S3_EDGE_BIN=/scratch/server/target/debug/checklist-transfer-edge)
fi

create_container 6g --name "$cargo" --network "$fixture_network" --cgroupns private \
    "${gate_options[@]}" "${external_mounts[@]}" -v "$lane/cargo:/scratch/cargo" \
    -v "$work:/scratch/runs/$run" "${cargo_mounts[@]}" -w /scratch/server \
    -e "CHECKLIST_GATE_RUN_DIR=/scratch/runs/$run" \
    --user "$gate_user" "${cargo_env[@]}" "$rust_image" \
    bash -euc '
        if [[ -v CHECKLIST_GATE_USER ]]; then
            [[ $EUID == 0 && -f /.dockerenv ]] || { echo "Requires a disposable root container." >&2; exit 2; }
        fi
        run_gate_user() {
            if [[ -n ${CHECKLIST_GATE_USER:-} ]]; then
                setpriv --reuid "${CHECKLIST_GATE_USER%:*}" --regid "${CHECKLIST_GATE_USER#*:}" --clear-groups -- "$@"
            else
                "$@"
            fi
        }
        record_cargo_peak() {
            local peak
            if read -r peak < /sys/fs/cgroup/memory.peak; then
                run_gate_user tee "$CHECKLIST_GATE_RUN_DIR/cargo-memory-peak" <<< "$peak" >/dev/null
            fi
        }
        trap record_cargo_peak EXIT
        if [[ -v CHECKLIST_4B_PG_TOOLS ]]; then
            "${CHECKLIST_4B_PG_TOOLS}/pg_dump" --version
            "${CHECKLIST_4B_PG_TOOLS}/pg_restore" --version
        fi
        if [[ -v CHECKLIST_5B_SHIM && ! -v CHECKLIST_GATE_PREBUILT ]]; then
            time cargo build --locked -p checklist-cli --bin checklist
        fi
        if [[ -v CHECKLIST_5B_TEST_SHIM && ! -v CHECKLIST_GATE_PREBUILT ]]; then
            time cargo build --locked -p checklist-cli-host --example checklist-stdio-fixture
        fi
        if [[ -v CHECKLIST_TEST_S3_EDGE_BIN && ! -v CHECKLIST_GATE_PREBUILT ]]; then
            time cargo build --locked -p checklist-objects --bin checklist-transfer-edge
        fi
        features=()
        if [[ -v CHECKLIST_3I_NATIVE_COMPONENT ]]; then
            features=(--features assembled-3i)
        fi
        if [[ -v CHECKLIST_6D_SCRATCH ]]; then
            if [[ -v CHECKLIST_GATE_PREBUILT ]]; then
                read -r capture < /gate-tests/native-capture
                (
                    cd /scratch/server/crates/checklist-cli-capture
                    export LD_LIBRARY_PATH="/scratch/server/target/debug/deps:/scratch/server/target/debug:$(rustc --print target-libdir)${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
                    time run_gate_user "/scratch/server/target/$capture" \
                        source_capture::snapshot::tests::linux_native_git_fixture --exact --nocapture
                )
            else
                time cargo test --locked -p checklist-cli-capture --lib \
                    source_capture::snapshot::tests::linux_native_git_fixture -- --exact --nocapture
            fi
        fi
        test_threads=(--test-threads=1)
        case_filters=()
        case ${CHECKLIST_3I_PARITY_SCOPE:-} in
            core) case_filters=(--skip parity::media:: --skip parity::storage::) ;;
            media-storage)
                case_filters=(--skip parity::communication:: --skip parity::projects::
                    --skip parity::streams:: --skip parity::work::)
                ;;
        esac
        if [[ -v CHECKLIST_3I_CASES ]]; then
            IFS=, read -ra exact <<< "$CHECKLIST_3I_CASES"
            case_filters+=(--exact "${exact[@]}")
        fi
        if [[ -v CHECKLIST_3I_SERVER ]]; then
            if [[ ! -v CHECKLIST_GATE_PREBUILT ]]; then
                time cargo build --locked -p checklist-server --bin checklist-server
            fi
            fixture=crates/checklist-transfer-edge/src/transfer_edge/qualification/mod.rs
            umask 077
            sed -n "s/^const KEY: &str = \"\([^\"]*\)\";$/\1/p" "$fixture" > "$CHECKLIST_3I_S3_ACCESS_FILE"
            sed -n "s/^const SECRET: &str = \"\([^\"]*\)\";$/\1/p" "$fixture" > "$CHECKLIST_3I_S3_SECRET_FILE"
            [[ -s $CHECKLIST_3I_S3_ACCESS_FILE && -s $CHECKLIST_3I_S3_SECRET_FILE ]]
            features=(--features assembled-3i)
            test_threads=(--test-threads=1)
            if [[ -v CHECKLIST_3I_REQUIRE_REFERENCE ]]; then
                echo "3I service leg with Swift reference on candidate $CHECKLIST_3I_CANDIDATE."
            else
                echo "3I Rust service leg. The macOS Swift receipt is required separately."
            fi
        fi
        if [[ -v CHECKLIST_GATE_PREBUILT ]]; then
            time bash /gate-tests/run "$@" -- --nocapture "${test_threads[@]}" "${case_filters[@]}"
            exit 0
        fi
        time cargo test --locked --no-fail-fast -p checklist-difftest "${features[@]}" "$@" -- --nocapture "${test_threads[@]}" "${case_filters[@]}"
    ' -- "${test_flags[@]}"
runner=(timeout -k 5 1050 docker start --attach "$cargo")
if [[ $role != single ]]; then
    # Libtest writes part of each case line before it has a result. Forward
    # complete lines so concurrent groups cannot splice parsed output together.
    runner=(bash -o pipefail -c '"$@" 2>&1 | awk "{ print; fflush() }"' -- "${runner[@]}")
fi
cargo_started=true
if $has_s3; then
    bash "$lane/server/crates/checklist-difftest/tests/s3_backend/run-with-garage-log-check.sh" \
        "$garage" "${runner[@]}" </dev/null &
else
    "${runner[@]}" </dev/null &
fi
# A foreground Docker client can defer Bash's signal trap until Cargo exits.
# Waiting on the child lets the trap stop the containers immediately instead.
wait "$!"
