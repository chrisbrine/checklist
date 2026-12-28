#!/usr/bin/env bash
# Executed on Nalgrove by service-gates.sh.
set -euo pipefail
umask 077

# Every gate that affected.py registers needs a label here, and the other way
# round (test_affected_service_gates.py).
configure_gates() {
has_s3=false
has_db=false
has_client=false
has_stdio_fixture=false
has_assembly=false
has_edge=false
has_pg_tools=false
has_pg_cluster_tools=false
has_recovery_probe=false
has_move_import=false
has_move_admin=false
has_s5=false
s5_case=s5::s5_move_and_catalog
has_server_base=false
has_durable_pg=false
has_native_cli=false
has_native_desktop=false
has_native_capture=false
has_native_component=false
has_store_admission=false
test_flags=()
root_gates=()
for gate; do
    case $gate in
        catalog|catalog_scoped) has_assembly=true; has_s3=true; has_db=true; has_client=true ;;
        harness) has_db=true ;;
        scenarios)
            has_assembly=true; has_s3=true; has_db=true; has_client=true; has_pg_tools=true
            has_move_import=true; has_native_capture=true
            if [[ ${CHECKLIST_GATE_SKIP_S5:-0} != 1
                && ,${CHECKLIST_3I_CASES:-$s5_case}, == *,"$s5_case",* ]]; then
                has_s5=true; has_move_admin=true
            fi ;;
        parity_projects) has_assembly=true; has_s3=true; has_db=true ;;
        parity_communication|parity_media|parity_storage|parity_storage_access|parity_streams|parity_workflow) has_assembly=true; has_s3=true; has_db=true; has_recovery_probe=true ;;
        s3_backend) has_s3=true; has_db=true; has_edge=true ;;
        object_lifecycle|object_retention|backup_capture|media_intake|incremental_backups|upload_reconcile) has_s3=true; has_db=true ;;
        activity|authority|communication|identity|media_authoring|media_decisions|media_decisions_terminal|owner_agents|owner_inbox|owner_slice|project_transfer|projects|retention_records|backup_records|review|triages|workflow_effort_compare|job_wakeups|reference_layout|workload_budgets) has_db=true ;;
        store_admission) has_db=true; has_store_admission=true ;;
        native_cli)
            has_assembly=true; has_s3=true; has_db=true; has_client=true; has_native_cli=true ;;
        native_capture) has_s3=true; has_db=true; has_client=true; has_native_capture=true; has_native_component=true ;;
        native_desktop)
            has_db=true; has_client=true; has_native_desktop=true; has_native_component=true ;;
        native_handoff|native_t3) has_db=true; has_native_component=true ;;
        # These need only PostgreSQL. The browser gates serve TLS, objects and
        # 127.0.0.91:9443 from the test process, in this run's own network namespace.
        browser_owner_writes|browser_reader|browser_reader_m2|browser_reader_m3|large_board|sql_plans) has_db=true ;;
        browser_media_review|browser_requests|browser_tickets|browser_ticket_records) has_db=true ;;
        browser_workspace_overview|browser_workspace_people|workspace_routes|pass43_cl888) has_db=true ;;
        client_protocol) has_client=true; has_stdio_fixture=true ;;
        move_export) has_client=true ;;
        server_base) has_server_base=true ;;
        move_import|move_verify)
            has_s3=true; has_db=true; has_client=true; has_move_import=true
            if [[ $gate == move_verify ]]; then has_move_admin=true; fi ;;
        *) echo "Unknown service gate: $gate" >&2; exit 2 ;;
    esac
    case $gate in
        parity_communication|parity_media|parity_storage|parity_storage_access|parity_streams|parity_workflow|object_retention|backup_capture) has_pg_tools=true ;;
        incremental_backups) has_pg_tools=true; has_pg_cluster_tools=true ;;
    esac
    case $gate in
        catalog|catalog_scoped|scenarios|parity_*|native_cli|native_desktop) root_gates+=("$gate") ;;
    esac
    # Gates that reach a production PostgreSQL durability guard keep default
    # durability: protect_upgrade (backup_records), the move importer
    # (move_import, move_verify, scenarios) and move_verify's PostgreSQL
    # readiness check (move_verify, scenarios) refuse fsync, full_page_writes
    # or synchronous_commit off (CL-775, CL-790). The cutover owner grant is
    # tested in checklist-server unit tests, not in service-gates-remote.sh.
    case $gate in
        backup_records|move_import|move_verify|scenarios)
            has_durable_pg=true ;;
    esac
    test_flags+=(--test "$gate")
done
}

# `--check GATE...` only validates the names. The launcher runs it before it
# checks, uploads or builds anything.
if [[ ${1-} == --check ]]; then
    shift
    configure_gates "$@"
    exit 0
fi

check_gate_quality() {
    local checker=$name-quality
    local -a flags=(--clippy-assembled)
    if [[ ${CHECKLIST_GATE_STRICT:-false} == true ]]; then flags+=(--strict-clippy); fi
    # The rustc metadata probe creates a temporary directory in its cwd.
    create_container 6g --role build --name "$checker" --network "$network" --cgroupns private \
        "${external_mounts[@]}" -v "$lane/server:/scratch/server" \
        -v "$lane/cargo:/scratch/cargo" -w /scratch/server --user "$(id -u):$(id -g)" \
        -e CARGO_HOME=/scratch/cargo -e CARGO_BUILD_JOBS=8 -e CARGO_TERM_COLOR=never \
        -e RUSTUP_DIST_SERVER=http://127.0.0.1:1 -e RUSTUP_UPDATE_ROOT=http://127.0.0.1:1 \
        "$rust_image" sh scripts/check-quality.sh "${flags[@]}"
    timeout -k 5 600 docker start --attach "$checker" </dev/null &
    wait "$!"
}

build_selected_gates() {
    local -a helpers=() features=(--features checklist-dev-features/difftest-fixture)
    local status=0 builder=$name-build
    if $has_client; then helpers+=(checklist); fi
    if $has_stdio_fixture; then helpers+=(checklist-stdio-fixture); fi
    if $has_edge; then helpers+=(checklist-transfer-edge); fi
    if $has_assembly; then helpers+=(checklist-server); fi
    if $has_native_capture; then helpers+=(native-capture); fi
    if $has_store_admission; then helpers+=(store-admission); fi
    if $has_assembly || $has_native_component; then
        features=(--features checklist-dev-features/difftest-fixture,checklist-difftest/assembled-3i)
    fi

    create_container 6g --role build --name "$builder" --network "$network" --cgroupns private \
        "${external_mounts[@]}" -v "$lane/server:/scratch/server" \
        -v "$lane/cargo:/scratch/cargo" \
        -v "$work:/build-run" -w /scratch/server --user "$(id -u):$(id -g)" \
        -e CARGO_HOME=/scratch/cargo -e CARGO_BUILD_JOBS=8 -e CARGO_TERM_COLOR=never \
        -e RUSTUP_DIST_SERVER=http://127.0.0.1:1 -e RUSTUP_UPDATE_ROOT=http://127.0.0.1:1 \
        -e SQLX_OFFLINE=true -e "RUSTUP_TOOLCHAIN=${rust_toolchain:-1.96.0}" "$rust_image" bash -euc '
            record_build_peak() {
                local peak
                if read -r peak < /sys/fs/cgroup/memory.peak; then
                    printf "%s\n" "$peak" > /build-run/build-memory-peak
                fi
            }
            trap record_build_peak EXIT
            : > /build-run/cargo-messages.json
            build_targets=()
            unit_helpers=()
            while [[ $1 != -- ]]; do
                case $1 in
                    checklist) build_targets+=(--bin checklist) ;;
                    checklist-stdio-fixture) build_targets+=(--example checklist-stdio-fixture) ;;
                    checklist-transfer-edge) build_targets+=(--bin checklist-transfer-edge) ;;
                    checklist-server) build_targets+=(--bin checklist-server) ;;
                    native-capture|store-admission) unit_helpers+=("$1") ;;
                esac
                shift
            done
            shift
            time cargo build --locked --workspace --message-format=json \
                ${build_targets[@]+"${build_targets[@]}"} "$@" >> /build-run/cargo-messages.json
            for helper in ${unit_helpers[@]+"${unit_helpers[@]}"}; do
                case $helper in
                    native-capture)
                        time cargo test --locked -p checklist-cli-capture --lib --no-run \
                            --message-format=json -p checklist-dev-features \
                            --features checklist-dev-features/difftest-fixture \
                            >> /build-run/cargo-messages.json ;;
                    store-admission)
                        time cargo test --locked -p checklist-store-runtime --lib --no-run \
                            --message-format=json -p checklist-dev-features \
                            --features checklist-dev-features/difftest-fixture \
                            >> /build-run/cargo-messages.json ;;
                esac
            done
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
append_run_file() {
    local file=$1 line=$2
    if [[ -n ${CHECKLIST_GATE_USER:-} ]]; then
        printf '%s\n' "$line" | setpriv --reuid "${CHECKLIST_GATE_USER%:*}" \
            --regid "${CHECKLIST_GATE_USER#*:}" --clear-groups -- tee -a "$file" >/dev/null
    else
        printf '%s\n' "$line" >> "$file"
    fi
}
run_gate_binary() {
    local gate=$1
    shift
    if [[ $gate == harness ]]; then
        local -x CHECKLIST_TEST_DATABASE_URL="$CHECKLIST_GATE_DIFFERENTIAL_URL"
    fi
    if [[ $gate == store_admission && -f /gate-tests/store-admission ]]; then
        local store_bin
        read -r store_bin < /gate-tests/store-admission
        local -x CHECKLIST_STORE_ADMISSION_BIN="$target/$store_bin"
    fi
    if [[ $gate == scenarios && -n ${CHECKLIST_GATE_S5_SCRATCH:-} ]]; then
        local -x CHECKLIST_3I_SCRATCH="$CHECKLIST_GATE_S5_SCRATCH"
        local -x PATH="/pg19/bin:$PATH"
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
    gate_started=$SECONDS
    gate_status=ok
    run_gate_binary "$gate" "$target/$binary" "$@" || {
        gate_status=failed
        failed+=("$gate")
    }
    gate_elapsed=$((SECONDS - gate_started))
    printf 'Service gate timing: %s %s %ss\n' "$gate" "$gate_status" "$gate_elapsed" >&2
    # Each gate binary is a batch: the host drops the fixture databases it left idle.
    if [[ -n ${CHECKLIST_GATE_RUN_DIR:-} ]]; then
        append_run_file "$CHECKLIST_GATE_RUN_DIR/batches-done" "$gate" || {
            echo "Could not notify fixture cleanup after $gate." >&2
            exit 1
        }
        append_run_file "$CHECKLIST_GATE_RUN_DIR/gate-timings" "$gate	$gate_status	$gate_elapsed" || {
            echo "Could not record gate timing after $gate." >&2
            exit 1
        }
    fi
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
store_admission_required = "store-admission" in helpers
store_admission = None
special_helpers = ("native-capture", "store-admission", "checklist-stdio-fixture")
binaries = {Path("debug") / name for name in helpers if name not in special_helpers}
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
        if (store_admission_required and artifact["kind"] == ["lib"]
                and artifact["name"] == "checklist_store_runtime" and message.get("profile", {}).get("test")):
            if store_admission is not None:
                sys.exit("Duplicate store admission fixture executable")
            store_admission = Path(message["executable"]).relative_to(container_target)
            binaries.add(store_admission)
        if (artifact["kind"] == ["test"] and artifact["name"] in selected
                and Path(artifact["src_path"]).is_relative_to(package)):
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
if store_admission_required and store_admission is None:
    sys.exit("Missing store admission fixture executable")
for binary in binaries:
    destination = artifacts / "target" / binary
    destination.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(target / binary, destination)
(artifacts / "tests").mkdir()
for name, (binary, source) in tests.items():
    (artifacts / "tests" / name).write_text(f"{binary}\t{source}\n")
if capture is not None:
    (artifacts / "tests" / "native-capture").write_text(f"{capture}\n")
if store_admission is not None:
    (artifacts / "tests" / "store-admission").write_text(f"{store_admission}\n")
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
# Refuse an unknown gate of the whole run before this worker takes a slot.
configure_gates "$@" "${all_gates[@]}"
name=checklist-gates-$run
pg=$name-pg
garage=$name-garage
cargo=$name-cargo
network=$name-net
slots=${CHECKLIST_SERVICE_GATE_SLOTS:-3}
lease_wait=${CHECKLIST_SERVICE_GATE_LEASE_WAIT_SECONDS:-10}
slot=0

started=$SECONDS
test_started=
test_elapsed=
# Docker can need half a minute to remove a container on a busy computer. Each
# wait ends as soon as the containers or the network are gone (CL-887).
cleanup_wait=60
cleanup_issues=()
slot_cleanup_unverified=false
pg_storage=none
pg_durability=none
creating=
pg_tools=
s5_helper=
fixture_watch=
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
# Usage: create_container MEMORY [--role ROLE] DOCKER-ARGS... All gate callers
# supply a role for the per-host write and tmpfs caps. On Nalgrove that
# also sets a 1 MiB swap limit which survives systemd reloads.
create_container() {
    local caps_text
    local -a caps=(--memory "$1" --memory-swap "$1") passed=() request=(flags --memory "$1")
    shift
    if [[ ${1-} == --role ]]; then
        request+=(--role "$2")
        shift 2
        while (( $# )); do
            if [[ $1 == --tmpfs ]]; then request+=(--tmpfs "$2"); shift 2; else passed+=("$1"); shift; fi
        done
        caps_text=$(python3 -B "$lane/server/scripts/disposable_caps.py" "${request[@]}") || return
        mapfile -t caps <<< "$caps_text"
    else
        passed=("$@")
    fi
    create_resource container create --rm --pull never "${caps[@]}" \
        --label org.checklist.test=1 \
        --label "com.docker.compose.project=$name" \
        --label "checklist.service-gates.run=$name" \
        --label "checklist.service-gates.slot=$slot" "${passed[@]}"
}
remove_containers() {
    timeout -k 1 10 docker stop -t 2 "$@" >/dev/null 2>&1 || true
    # Auto-remove handles started containers. Remove any remaining stopped
    # containers and let Docker remove their anonymous volumes.
    timeout -k 1 10 docker container rm --volumes "$@" >/dev/null 2>&1 || true
}
check_host_input() {
    local path=$lane relative=$1
    while [[ $relative == */* ]]; do
        path+=/${relative%%/*}
        relative=${relative#*/}
        [[ ! -L $path && -d $path ]] || return 1
    done
    [[ ! -L $path/$relative && -f $path/$relative ]]
}

prepare_s5_scratch() {
    local private=$work-s5 target=$work-s5/scratch image=$work-s5/scratch.ext4
    mkdir -m 0700 "$private"
    mkdir -m 0700 "$target"
    truncate -s 2G "$image"
    timeout -k 2 30 mkfs.ext4 -q -F -L checklist-gate "$image"
    timeout -k 2 30 sudo -n mount -t ext4 -o loop,nodev,nosuid,noexec "$image" "$target"
    [[ $(findmnt -rn -o FSTYPE --mountpoint "$target") == ext4 ]]
    timeout -k 2 10 sudo -n mkdir -m 0700 "$target/workspace" "$target/garage"
    local in_container=/srv/appdata/checklist/move/gate
    cargo_mounts+=(--mount "type=bind,src=$target/workspace,dst=$in_container")
    cargo_env+=(-e "CHECKLIST_GATE_S5_SCRATCH=$in_container")
}
start_s5_durability() {
    local relative=server/crates/checklist-difftest/fixtures/7Ac/s5_durability.py
    local hook
    check_host_input "$relative" || { echo "Unsafe service-gate host input: $relative" >&2; return 1; }
    hook=$(python3 -B -c 'import json,sys; print(json.dumps(sys.argv[1:]))' \
        python3 -B "/scratch/$relative" relay "/scratch/runs/$run/s5-garage.sock")
    cargo_env+=(-e "CHECKLIST_7AC_GARAGE_DURABILITY_HOOK=$hook")
    timeout -k 5 1020 sudo -n python3 -IB "$lane/$relative" host "$run" "$slot" "$pg_id" "$garage_image_id" </dev/null &
    s5_helper=$!
    until_ready 10 test -S "$work/s5-garage.sock" || { echo 'S5 Garage helper did not open its private socket.' >&2; return 1; }
}
remove_s5_scratch() (
    [[ -n ${work:-} && -d $work-s5 ]] || return 0
    cd "$work-s5" || return
    if [[ -d scratch ]]; then
        if mountpoint -q scratch; then
            timeout -k 2 20 sudo -n umount scratch || return
        fi
        rmdir scratch || return
    fi
    if [[ -f scratch.ext4 ]]; then
        local devices
        devices=$(timeout -k 2 10 sudo -n losetup -j scratch.ext4) || return
        [[ -z $devices ]] || return 1
        ls -ld scratch.ext4 && du -sh scratch.ext4 && rm -- scratch.ext4 && [[ ! -e scratch.ext4 ]] || return
    fi
    cd .. && rmdir "$work-s5" && [[ ! -e $work-s5 ]]
)
remove_move_files() (
    [[ -n ${work:-} && -d $work ]] || return 0
    cd "$work" || return
    if [[ -S s5-garage.sock ]]; then
        ls -ld s5-garage.sock && du -sh s5-garage.sock && rm -- s5-garage.sock && [[ ! -e s5-garage.sock ]] || return
    fi
    if [[ -f s5-garage.stop ]]; then
        ls -ld s5-garage.stop && du -sh s5-garage.stop && rm -- s5-garage.stop && [[ ! -e s5-garage.stop ]] || return
    fi
    if [[ -f garage-admin-token ]]; then
        ls -ld garage-admin-token && du -sh garage-admin-token && rm -- garage-admin-token &&
            [[ ! -e garage-admin-token ]] || return
    fi
)
containers_removed() {
    local remaining
    local -a containers
    remaining=$(timeout -k 1 10 docker ps -aq --no-trunc \
        --filter "label=checklist.service-gates.run=$name") || return 1
    [[ -n $remaining ]] || return 0
    read -r -a containers <<< "${remaining//$'\n'/ }"
    remove_containers "${containers[@]}"
    return 1
}
network_removed() {
    local remaining
    local -a networks
    remaining=$(timeout -k 1 10 docker network ls -q --no-trunc \
        --filter "label=checklist.service-gates.run=$name") || return 1
    [[ -n $remaining ]] || return 0
    read -r -a networks <<< "${remaining//$'\n'/ }"
    timeout -k 1 10 docker network rm "${networks[@]}" >/dev/null 2>&1 || true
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
# PostgreSQL data on the HDD goes to the bulk root's own Trash (same filesystem).
retire_pgdata() {
    if [[ -z ${pgdata_bulk:-} ]]; then
        mv "$pgdata" "$root/.Trash/$run/pgdata"
        return
    fi
    mkdir -p "$pgdata_bulk/.Trash/$run" && mv "$pgdata" "$pgdata_bulk/.Trash/$run/pgdata" &&
        rmdir "$pgdata_bulk/runs/$run"
}
# After each prebuilt gate binary (a batch), drop the fixture databases it left
# idle on the disposable PostgreSQL, never with FORCE (CL-775).
watch_fixture_batches() {
    local stop=false seen=0 count rc pending_failure=0
    # Bash defers traps until the foreground helper finishes. Request a
    # stop without skipping the command's status or dropping an earlier error.
    trap 'stop=true' USR1
    trap 'exit 1' HUP INT TERM
    while ! "$stop"; do
        if ! sleep 5; then
            rc=$?
            echo "Fixture cleanup watcher sleep failed (exit $rc)." >&2
            return 1
        fi
        "$stop" && break
        [[ -f $work/batches-done ]] || continue
        if ! count=$(wc -l < "$work/batches-done"); then
            rc=$?
            echo "Fixture cleanup watcher could not read $work/batches-done (exit $rc)." >&2
            return 1
        fi
        (( count > seen )) || continue
        if python3 -B "$lane/server/scripts/fixture_db_cleanup.py" --min-idle-seconds 120 --quiet-seconds 10 \
            -- timeout -k 2 60 docker exec -i "$pg" psql -h 127.0.0.1 -p "$pg_port" -U postgres -d postgres; then
            seen=$count
            pending_failure=0
        else
            rc=$?
            pending_failure=1
            echo "Fixture database cleanup failed; retrying while the run continues (exit $rc)." >&2
        fi
    done
    if (( pending_failure != 0 )); then
        echo 'Fixture cleanup watcher exiting with unresolved cleanup failure.' >&2
    fi
    return "$pending_failure"
}
record_group_report() {
    local group_status=$1 report_elapsed test_time
    [[ -n ${shared:-} && -d ${shared:-} && ${role:-single} != audit && -n ${run:-} ]] || return 0
    report_elapsed=$((SECONDS - started))
    if [[ -n ${test_elapsed:-} ]]; then
        test_time=$test_elapsed
    elif [[ -n ${test_started:-} ]]; then
        test_time=$((SECONDS - test_started))
    else
        test_time=0
    fi
    mkdir -p "$shared/group-reports" 2>/dev/null || return 0
    python3 -B - "$shared/group-reports/$run.json" "${work:-}/gate-timings" "$run" "${role:-single}" \
        "$slot" "$group_status" "$report_elapsed" "$test_time" "${pgdata:-}" "${pg_storage:-none}" \
        "${pg_durability:-none}" "${gates[@]+"${gates[@]}"}" <<'PY' 2>/dev/null || true
import json
from pathlib import Path
import sys

dest, timings_path, run, role, slot, status, elapsed_s, test_s, pg_data, pg_storage, pg_durability, *gates = sys.argv[1:]
timings = []
timings_file = Path(timings_path)
if timings_path and timings_file.is_file():
    for line in timings_file.read_text().splitlines():
        parts = line.split("\t")
        if len(parts) == 3:
            timings.append({"gate": parts[0], "status": parts[1], "elapsed_s": int(parts[2])})
payload = {
    "run": run,
    "role": role,
    "slot": int(slot) if slot.isdigit() else slot,
    "status": int(status) if status.lstrip("-").isdigit() else status,
    "elapsed_s": int(elapsed_s),
    "test_elapsed_s": int(test_s),
    "limit_s": 1050,
    "pg_data": pg_data or "none",
    "pg_storage": pg_storage,
    "pg_durability": pg_durability,
    "gates": gates,
    "gate_timings": timings,
    "cleanup": "not finished",
}
Path(dest).write_text(json.dumps(payload, sort_keys=True) + "\n")
PY
}
release_worker_lock() {
    [[ -n ${work:-} && -f $work/worker.lock ]] || return 0
    [[ ! -L $root/.Trash && ! -L $root/.Trash/$run ]] &&
        mkdir -p "$root/.Trash/$run" &&
        mv -T -- "$work/worker.lock" "$root/.Trash/$run/worker.lock"
}
retire_batch_files() {
    # Builders can leave partial Cargo output even before publishing ready.
    # This runs only once the current run's containers are confirmed gone.
    [[ -n ${work:-} && -d $work ]] || return 0
    local file dest=$root/.Trash/$run
    for file in cargo-messages.json batches-done gate-timings; do
        [[ -e $work/$file || -L $work/$file ]] || continue
        [[ ! -L $work && -f $work/$file && ! -L $work/$file &&
           -d $dest && ! -L $dest && ! -L $root/.Trash ]] || return 1
        mv -nT -- "$work/$file" "$dest/$file" || return 1
        [[ ! -e $work/$file && ! -L $work/$file ]] || return 1
    done
    return 0
}
# Move the files of a run whose containers are gone to the Trash. What stays is an issue of the cleanup.
retire_run_files() {
    retire_batch_files || cleanup_issues+=("gate batch files in $work")
    remove_move_files || cleanup_issues+=("move admin files in $work")
    remove_s5_scratch || cleanup_issues+=("S5 scratch $work-s5")
    if [[ -n ${pg_tools:-} && -d $pg_tools ]] && ! mv "$pg_tools" "$root/.Trash/$run/pg19"; then
        cleanup_issues+=("PostgreSQL tools $pg_tools")
    fi
    if [[ -n ${pgdata:-} && -d $pgdata ]] && ! retire_pgdata; then
        cleanup_issues+=("PostgreSQL data $pgdata")
    fi
}
volumes_removed() {
    timeout -k 2 "$cleanup_wait" docker compose -p "$name" -f - down -v --remove-orphans \
        <<< 'services: {cleanup: {image: scratch}}'
}
# Usage: left_behind container|network. Names what Docker still has of this run.
left_behind() {
    local names
    local -a list=(ps -a --format '{{.Names}}')
    if [[ $1 == network ]]; then list=(network ls --format '{{.Name}}'); fi
    if names=$(timeout -k 1 10 docker "${list[@]}" --filter "label=checklist.service-gates.run=$name"); then
        names=${names//$'\n'/ }
        echo "$1 ${names:-of $name, not listed any more}"
    else
        echo "$1 of $name (Docker did not answer)"
    fi
}
note_left_files() {
    local path
    for path in "${pgdata:-}" "${pg_tools:-}"; do
        if [[ -n $path && -d $path ]]; then cleanup_issues+=("data $path"); fi
    done
    if [[ -n ${work:-} && -d $work-s5 ]]; then cleanup_issues+=("S5 scratch $work-s5"); fi
}
# Add how the cleanup ended to the report that the summary reads.
report_cleanup() {
    local report=${shared:-}/group-reports/${run:-}.json
    [[ -f $report ]] || return 0
    python3 -B - "$report" "$((SECONDS - started))" "$@" <<'PY' ||
import json
import os
from pathlib import Path
import sys

dest, elapsed_s, cleanup_s, *issues = sys.argv[1:]
report = json.loads(Path(dest).read_text())
report.update(elapsed_s=int(elapsed_s), cleanup="not confirmed" if issues else "ok", cleanup_s=int(cleanup_s), cleanup_issues=issues)
fresh = Path(dest + ".new")
fresh.write_text(json.dumps(report, sort_keys=True) + "\n")
os.replace(fresh, dest)
PY
        echo "Could not add the cleanup of $name to the summary." >&2
}
# Say how the tests and the cleanup ended, each for itself. A cleanup that is not confirmed never ends with 0.
finish_worker() {
    local status=$1 cleanup_s=$2 tests issue note
    # The launcher reads 75 as a busy slot and would start the group again.
    if (( status == 75 )); then status=1; fi
    tests="ended with exit $status"
    if (( status == 0 )); then tests=ok; elif [[ -z ${test_started:-} ]]; then tests="not started, exit $status"; fi
    report_cleanup "$cleanup_s" ${cleanup_issues[@]+"${cleanup_issues[@]}"}
    if (( ${#cleanup_issues[@]} == 0 )); then
        release_worker_lock || echo "Could not retire the lock of $name." >&2
        echo "Result of $name: tests $tests, cleanup ok (${cleanup_s}s)."
    else
        note="Left behind:"
        if [[ ${role:-single} != audit && -n ${work:-} && -f $work/worker.lock ]]; then
            note="Left behind, the next gate run tries again:"
        fi
        echo "Result of $name: tests $tests, cleanup NOT CONFIRMED (${cleanup_s}s). $note"
        for issue in "${cleanup_issues[@]}"; do echo "  - $issue"; done
        if (( status == 0 )); then status=1; fi
    fi
    echo "Nalgrove service gates and cleanup: $((SECONDS - started))s"
    exit "$status"
}
cleanup() {
    local status=$? pending launch_verified=true watch_status=0 cleanup_started=$SECONDS
    cleanup_issues=()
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
            cleanup_issues+=("creation of a $creating of $name, not verified")
            launch_verified=false
        fi
    fi
    if [[ -n $fixture_watch ]]; then
        if ! kill -USR1 "$fixture_watch" 2>/dev/null; then
            echo "Fixture cleanup watcher for $name was not running at shutdown." >&2
            cleanup_issues+=("fixture databases (the watcher was gone)")
        fi
        wait "$fixture_watch" || watch_status=$?
        if (( watch_status != 0 )); then
            echo "Fixture cleanup watcher failed for $name (exit $watch_status)." >&2
            cleanup_issues+=("fixture databases (the watcher ended with exit $watch_status)")
        fi
    fi
    report_memory || true
    if [[ -n ${pgdata:-} ]]; then report_postgres_memory || true; fi
    if [[ -n $s5_helper ]]; then
        # Let any in-flight Docker create finish before scanning its run label.
        if kill -0 "$s5_helper" 2>/dev/null; then : > "$work/s5-garage.stop" || cleanup_issues+=("stop request for the S5 helper"); fi
        wait "$s5_helper" || true
    fi
    record_group_report "$status"
    if until_ready "$cleanup_wait" containers_removed && $launch_verified; then
        retire_run_files
        echo 'Disposable containers removed.'
        if until_ready "$cleanup_wait" network_removed; then
            echo 'Disposable network removed.'
        else
            cleanup_issues+=("$(left_behind network)")
        fi
    else
        cleanup_issues+=("$(left_behind container)" "$(left_behind network)")
        note_left_files
    fi
    volumes_removed || cleanup_issues+=("volumes of $name")
    finish_worker "$status" "$((SECONDS - cleanup_started))"
}
# This worker and its children hold the lock as long as one of them lives. A
# later run proves with it that an unfinished cleanup has no owner any more.
# The file gets its name only when it is locked, so nobody can take it before.
hold_worker_lock() {
    mkdir -p "$work" || return
    exec 7>"$work/worker.lock.new" || return
    flock -n 7 && mv -T -- "$work/worker.lock.new" "$work/worker.lock"
}

valid_left_pgdata() {
    local path=$1 base dir= part
    local -a parts
    [[ $path == /*/runs/"$run"/pgdata && $path != */../* && $path != */./* && $path != *//* ]] || return 1
    [[ -d $path && ! -L $path ]] || return 1
    base=${path%/runs/"$run"/pgdata}
    [[ ! -L $base/.Trash && ! -L $base/.Trash/$run ]] || return 1
    IFS=/ read -r -a parts <<< "${path#/}"
    for part in "${parts[@]}"; do
        dir+=/$part
        [[ ! -L $dir ]] || return 1
    done
}

# Finish the cleanup of one ended run. Its lock is ours, so its worker is gone.
finish_left_cleanup() {
    run=$1 work=$root/runs/$1 name=checklist-gates-$1 pg_tools=$root/runs/$1/pg19 pgdata='' pgdata_bulk='' cleanup_issues=()
    IFS= read -r pgdata < "$work/worker.lock" || true
    if valid_left_pgdata "$pgdata"; then
        if [[ $pgdata != "$work/pgdata" ]]; then pgdata_bulk=${pgdata%/runs/"$run"/pgdata}; fi
    else
        pgdata=
    fi
    if ! { until_ready 15 containers_removed && until_ready 15 network_removed && volumes_removed; }; then return 1; fi
    mkdir -p "$root/.Trash/$run" || return 1
    retire_run_files
    if (( ${#cleanup_issues[@]} )); then
        printf '  - %s\n' "${cleanup_issues[@]}" >&2
        return 1
    fi
    release_worker_lock || return 1
    echo "Finished the cleanup of the ended gate run $run."
}

finish_left_cleanups() {
    local lock other status deadline=$((SECONDS + 60))
    local id_pattern='^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}(-(s5|[1-9][0-9]*)(-retry)?)?$'
    for lock in "$root"/runs/*/worker.lock; do
        other=${lock%/worker.lock}
        [[ -f $lock && ! -L $lock && ! -L $other ]] || continue
        other=${other##*/}
        [[ $other != "$run" && $other =~ $id_pattern ]] || continue
        if (( SECONDS >= deadline )); then
            echo "Stopped leftover cleanup scan after 60s; remaining runs wait for the next gate run." >&2
            break
        fi
        status=0
        (
            opened=false
            rc=0
            {
                exec 2>&9 9>&-
                opened=true
                flock -n -E 75 8 || exit
                [[ -f $lock && ! -L $lock && $lock -ef /dev/fd/8 ]] || exit 76
                finish_left_cleanup "$other"
            } 8<"$lock" || rc=$?
            if ! $opened && [[ ! -e $lock && ! -L $lock ]]; then exit 76; fi
            exit "$rc"
        ) 9>&2 2>/dev/null || status=$?
        if (( status != 0 && status != 75 && status != 76 )); then
            # Docker is slow or something is in use. Continue so later runs are not starved.
            echo "Could not finish the cleanup of the ended gate run $other." >&2
        fi
    done
    return 0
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
        slot_cleanup_unverified=true
    fi
    creating=
    return 1
}

# Keep slot 1 on the original workspace and lease, including during rollout.
slot_path_is_linked() {
    local path=$1
    [[ -L $root || ( $path != "$root" && -L $root/slots ) || -L $path || -L $path/lease ]]
}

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
            fi
            if slot_path_is_linked "$lane"; then
                echo "Linked service-gate workspace or lease: $lane" >&2
                unusable[slot]=1
                continue
            fi
            if (( slot > 1 )); then mkdir -p "$lane" || return; fi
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
        timeout -k 1 3 docker container rm --volumes "$id" ||
            echo "Could not retire stopped test container $id in slot $candidate_slot." >&2
    done
}

retire_stopped_containers() {
    local inventory id container run_label slot_label state extra idle_lane
    local candidate_slot lease parent_name=checklist-gates-${shared##*/}
    local run_pattern='^checklist-gates-[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}(-(s5|[1-9][0-9]*)(-retry)?)?$'
    local row='{{.ID}}|{{.Names}}|{{.Label "checklist.service-gates.run"}}'
    local -a by_slot=() ids=()
    row+='|{{.Label "checklist.service-gates.slot"}}|{{.State}}'
    inventory=$(timeout -k 1 3 docker ps -a --no-trunc \
        --filter 'label=checklist.service-gates.run' --filter 'label=org.checklist.test=1' \
        --filter status=created --filter status=exited --filter status=dead \
        --format "$row") || {
            echo "Could not inventory stopped test containers for cleanup." >&2
            return 0
        }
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
        idle_lane=$root
        if (( candidate_slot > 1 )); then idle_lane=$root/slots/$candidate_slot; fi
        if slot_path_is_linked "$idle_lane"; then continue; fi
        lease=$idle_lane/lease
        [[ -f $lease ]] || continue
        read -r -a ids <<< "${by_slot[candidate_slot]}"
        # Hold this slot's lease for removal. Non-force removal refuses
        # containers that started after the inventory.
        (flock -n -E 75 8 && retire_slot_containers "${ids[@]}") \
            8<"$lease" >/dev/null || {
                if [[ $? != 75 ]]; then
                    echo "Could not check stopped test containers in slot $candidate_slot." >&2
                fi
            }
    done
}

if [[ $role != audit ]]; then
    hold_worker_lock || { echo "Could not lock $work." >&2; exit 1; }
    retire_stopped_containers
    finish_left_cleanups
fi
lease_started=$SECONDS
acquire_slot || {
    status=$?
    trap - EXIT
    if ! $slot_cleanup_unverified; then
        release_worker_lock || echo "Could not retire the lock of $name." >&2
    fi
    exit "$status"
}
echo "Service gate slot $slot acquired after $((SECONDS - lease_started))s (run $run)."
started=$SECONDS

# Preserve unchanged source mtimes and move obsolete files out of the snapshot
# without deleting them. Cargo always sees this checkout at /scratch/server.
mount_tops=$(python3 - "$lane" "$shared/source.tar" "$work" "$root/.Trash/$run" <<'PY'
from contextlib import contextmanager
from pathlib import Path, PurePosixPath
from hashlib import sha256
import errno
import json
import os
import stat
import sys
import tarfile
from uuid import uuid4

root, archive, work, trash = map(Path, sys.argv[1:])
manifest = root / "source-files"
incoming = set()
references = {"reference/manifest.json", "reference/3A-result.json", "reference/catalog.json"}
source = ("server/", "quality/", "apps/macos/Sources/", "apps/macos/Tests/",
          "Sources/", "Tests/", "Packages/ChecklistShared/")
audit_files = {"docs/server/architecture.md", "apps/macos/Package.swift", "Package.swift", "Package.resolved"}
reserved = {"cargo", "runs", "slots", "lease", ".Trash", "source-files", "reference", ".git", "audit-receipts"}
quality = archive.with_name("quality.tar")
marker = ".gate-build-inputs.json"

@contextmanager
def directory(path, create=False):
    flags = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW
    parent = os.open(path.anchor, flags)
    try:
        for name in path.parts[1:]:
            try:
                child = os.open(name, flags, dir_fd=parent)
            except FileNotFoundError:
                if not create:
                    raise
                try:
                    os.mkdir(name, dir_fd=parent)
                except FileExistsError:
                    pass
                child = os.open(name, flags, dir_fd=parent)
            os.close(parent)
            parent = child
        yield parent
    finally:
        os.close(parent)

@contextmanager
def regular(parent, name, mode="rb"):
    def opener(name, flags):
        return os.open(name, flags | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=parent)

    with open(name, mode, opener=opener) as stream:
        if not stat.S_ISREG(os.fstat(stream.fileno()).st_mode):
            raise ValueError(f"Not a regular service-gate file: {name}")
        yield stream

@contextmanager
def snapshot_file(path):
    with directory(path.parent) as parent, regular(parent, path.name) as stream:
        with tarfile.open(fileobj=stream) as snapshot:
            yield snapshot

def replace_entry(parent, temporary, name):
    try:
        os.replace(temporary, name, src_dir_fd=parent, dst_dir_fd=parent)
    except BaseException:
        os.unlink(temporary, dir_fd=parent)
        raise

def sync_file(path, payload, mode):
    with directory(path.parent, create=True) as parent:
        try:
            with regular(parent, path.name) as stream:
                current = os.fstat(stream.fileno())
                if current.st_nlink == 1 and stat.S_IMODE(current.st_mode) == mode and stream.read() == payload:
                    return
        except OSError as error:
            if error.errno not in (errno.ENOENT, errno.ELOOP):
                raise
        temporary = f".gate-sync-{uuid4().hex}"
        with regular(parent, temporary, "xb") as stream:
            try:
                stream.write(payload)
                stream.flush()
                os.fchmod(stream.fileno(), mode)
            except BaseException:
                os.unlink(temporary, dir_fd=parent)
                raise
        replace_entry(parent, temporary, path.name)

def sync_link(path, target):
    with directory(path.parent, create=True) as parent:
        try:
            if os.readlink(path.name, dir_fd=parent) == target:
                return
        except FileNotFoundError:
            pass
        except OSError as error:
            if error.errno != errno.EINVAL:
                raise
        temporary = f".gate-sync-{uuid4().hex}"
        os.symlink(target, temporary, dir_fd=parent)
        replace_entry(parent, temporary, path.name)

def move(source_path, destination):
    with directory(source_path.parent) as src, directory(destination.parent, create=True) as dst:
        os.rename(source_path.name, destination.name, src_dir_fd=src, dst_dir_fd=dst)

def allowed_path(name):
    path = PurePosixPath(name)
    return (path.parts and not path.is_absolute() and path.as_posix() == name
            and ".." not in path.parts and path.parts[0] not in reserved and name != "server"
            and path.parts[:2] != ("server", "target") and "\n" not in name)

with snapshot_file(quality) as snapshot:
    markers = [member for member in snapshot if member.name == marker and member.isfile()]
    if len(markers) != 1:
        sys.exit("Missing or duplicate service-gate build-input manifest")
    external = json.load(snapshot.extractfile(markers[0]))
    if not isinstance(external, dict):
        sys.exit("Invalid service-gate build-input manifest")
    for name, expected in external.items():
        path = PurePosixPath(name)
        if not allowed_path(name) or path.parts[0] == "server":
            sys.exit(f"Invalid external Rust build input {name}")
        try:
            member = snapshot.getmember(name)
        except KeyError:
            sys.exit(f"Missing Rust build input {name} in service-gate upload")
        if not member.isfile() or sha256(snapshot.extractfile(member).read()).hexdigest() != expected:
            sys.exit(f"Invalid Rust build input {name} in service-gate upload")

def archive_members():
    for bundle in (archive, quality):
        with snapshot_file(bundle) as snapshot:
            for member in snapshot:
                if bundle == quality and member.name == marker:
                    continue
                yield snapshot, member

def empty_children(path):
    # A symlink is a leaf, including links whose target is a directory.
    with directory(path) as parent, os.scandir(parent) as entries:
        return [(path / entry.name, entry.is_dir(follow_symlinks=False)) for entry in entries]

def retire_empty_folders(scope):
    directories = []
    pending = [scope]
    while pending:
        path = pending.pop()
        try:
            children = empty_children(path)
        except FileNotFoundError:
            continue
        directories.append((path, children))
        pending.extend(child for child, is_dir in children if is_dir and child != root / "server/target")
    empty = set()
    for folder, children in reversed(directories):
        if all(child in empty for child, _ in children):
            empty.add(folder)
    for folder in empty:
        if folder.parent not in empty:
            move(folder, trash / "empty-source-folders" / folder.relative_to(root))

for folder in (root / "server/target", root / "cargo", trash):
    with directory(folder, create=True):
        pass

for snapshot, member in archive_members():
    if member.name in references and member.isfile():
        destination = work / member.name
        with directory(destination.parent, create=True) as parent, regular(parent, destination.name, "xb") as output:
            output.write(snapshot.extractfile(member).read())
        continue
    name = member.name
    if (not (member.isfile() or member.issym()) or not allowed_path(name)
            or not (name.startswith(source) or name in audit_files or name in external) or name in incoming):
        raise ValueError("unexpected service-gate source entry")
    incoming.add(name)
    if member.issym():
        sync_link(root / name, member.linkname)
    else:
        sync_file(root / name, snapshot.extractfile(member).read(), member.mode & 0o777)

with directory(root) as parent:
    try:
        with regular(parent, manifest.name) as stream:
            obsolete = set(os.fsdecode(stream.read()).split("\n")) - incoming - {""}
    except FileNotFoundError:
        obsolete = set()
for old in obsolete:
    if not allowed_path(old):
        raise ValueError("unexpected retired service-gate source entry")
    try:
        move(root / old, trash / old)
    except FileNotFoundError:
        pass
for scope in source:
    retire_empty_folders(root / scope)
sync_file(manifest, os.fsencode("".join(f"{name}\n" for name in sorted(incoming))), 0o600)
if work == archive.parent:
    for bundle in (archive, quality):
        move(bundle, trash / bundle.name)

with directory(root) as parent:
    for top in sorted({name.split("/", 1)[0] for name in incoming} - {"server"}):
        if stat.S_ISLNK(os.stat(top, dir_fd=parent, follow_symlinks=False).st_mode):
            raise ValueError(f"Linked service-gate mount source: {top}")
        print(top)
PY
)
external_mounts=()
while IFS= read -r top; do
    [[ -n $top ]] || continue
    external_mounts+=(-v "$lane/$top:/scratch/$top:ro")
done <<< "$mount_tops"
echo "Service gate slot $slot synchronized source (run $run)."
for helper in disposable_caps.py heavy_budget.py heavy_budget.json fixture_db_cleanup.py \
    service_gates_audit.py service_gates_audit_io.py service-gates-rust.Dockerfile; do
    check_host_input "server/scripts/$helper" ||
        { echo "Unsafe service-gate host input: server/scripts/$helper" >&2; exit 1; }
done
check_host_input "server/rust-toolchain.toml" ||
    { echo 'Unsafe service-gate host input: server/rust-toolchain.toml' >&2; exit 1; }

# Cargo never removes output from an earlier configuration (other features,
# flags, toolchain or lockfile), so a lane's target folder grows with every run.
# Under the lane lease, at most every 6 hours, when the folder is over its cap,
# move each whole unit that no build read for the keep window to the run trash.
# Whole units only: a partly moved unit could keep a fresh fingerprint with a
# missing input. The window counts back from the lane's newest read, so an idle
# lane keeps the working set of its last build. Linux relatime refreshes a read
# file's access time at most once a day, so keep the window above 24 hours.
python3 - "$lane/server/target" "$root/.Trash/$run/stale-cargo-output" \
    "${CHECKLIST_SERVICE_GATE_TARGET_CAP_GB:-40}" "${CHECKLIST_SERVICE_GATE_TARGET_KEEP_HOURS:-36}" 6 <<'PY' ||
import os
import re
import sys
import time
from pathlib import Path

target, trash = Path(sys.argv[1]), Path(sys.argv[2])
cap_bytes = float(sys.argv[3]) * 1e9
# relatime refreshes a read file's access time at most once a day: a window under
# 30 hours could move a unit that the last build used.
keep_seconds = max(float(sys.argv[4]), 30.0) * 3600
every_seconds = float(sys.argv[5]) * 3600
now = time.time()
stamp = target / ".gate-trim-stamp"
if not target.is_dir() or target.is_symlink():
    sys.exit(0)
try:
    if now - stamp.stat().st_mtime < every_seconds:
        sys.exit(0)
except FileNotFoundError:
    pass
HASHED = re.compile(r"^.+-([0-9a-f]{16})(\..+)?$")

def scan(path):
    """Return (bytes, newest use) of a file or folder, links not followed.

    A file counts its last read or write. A folder counts only its last change:
    listing a folder (this scan, du, find) refreshes its access time. A time in
    the future (an unpacked archive, a clock step) counts as now, so one such
    file cannot make every unit look old.
    """
    info = path.lstat()
    if not path.is_dir() or path.is_symlink():
        return info.st_size, min(max(info.st_atime, info.st_mtime), now)
    size, newest = 0, 0.0
    for folder, _, files in os.walk(path):
        newest = max(newest, os.lstat(folder).st_mtime)
        for name in files:
            info = os.lstat(os.path.join(folder, name))
            size += info.st_size
            newest = max(newest, info.st_atime, info.st_mtime)
    return size, min(newest, now)

profiles = []
for folder, subfolders, _ in os.walk(target):
    if ".fingerprint" in subfolders:
        profiles.append(Path(folder))
    depth = len(Path(folder).relative_to(target).parts)
    subfolders[:] = [] if depth >= 3 else [s for s in subfolders if not s.startswith(".")]
if not profiles:
    print(f"warning: no Cargo profile folder (.fingerprint) below {target}; nothing trimmed.")
units, total, newest = {}, 0, 0.0
for profile in profiles:
    # .fingerprint comes first, so each unit lists its fingerprint first and it moves
    # first. If a move then stops, the unit has no fingerprint and Cargo rebuilds it;
    # a fingerprint left beside a missing output or OUT_DIR could fail a build.
    for kind in (".fingerprint", "build", "deps", "examples", "incremental"):
        if not (profile / kind).is_dir():
            continue
        for entry in (profile / kind).iterdir():
            match = HASHED.match(entry.name)
            if kind == "incremental":
                key = (profile, kind, entry.name)
            elif match:
                key = (profile, "unit", match.group(1))
            else:
                continue
            size, seen = scan(entry)
            unit = units.setdefault(key, {"paths": [], "size": 0, "seen": 0.0})
            unit["paths"].append(entry)
            unit["size"] += size
            unit["seen"] = max(unit["seen"], seen)
            total += size
            newest = max(newest, seen)
moved = moved_bytes = failed = 0
if total > cap_bytes:
    for unit in units.values():
        if unit["seen"] >= newest - keep_seconds:
            continue
        try:
            for path in unit["paths"]:
                destination = trash / path.relative_to(target)
                destination.parent.mkdir(parents=True, exist_ok=True)
                path.rename(destination)
        except OSError as error:
            failed += 1
            print(f"warning: could not move {path}: {error}", file=sys.stderr)
            continue
        moved += 1
        moved_bytes += unit["size"]
if not failed:
    stamp.touch()
print(f"Build folder {total / 1e9:.1f} GB (cap {cap_bytes / 1e9:.0f} GB); "
      f"moved {moved} stale units, {moved_bytes / 1e9:.1f} GB, to the run trash"
      + (f"; {failed} units not moved. Will retry next run." if failed else "."))
PY
    echo "Service gate slot $slot could not trim its build folder; continuing." >&2

configure_gates "$@"

# These images are already cached on Nalgrove. Pull only a missing image.
ensure_image() {
    timeout 10 docker image inspect "$1" >/dev/null 2>&1 ||
        timeout 180 docker pull "$1" >/dev/null
}
ensure_rust_image() {
    local base_rust_image base_rust_image_id lock_dir=$root/audit-receipts
    rust_toolchain=$(python3 -B "$lane/server/scripts/service_gates_audit.py" toolchain-channel \
        "$lane/server/rust-toolchain.toml")
    base_rust_image=rust:${rust_toolchain}-bookworm
    ensure_image "$base_rust_image"
    base_rust_image_id=$(timeout 10 docker image inspect --format '{{.Id}}' "$base_rust_image")
    [[ $base_rust_image_id =~ ^sha256:[0-9a-f]{64}$ ]]
    rust_image=$(python3 -B "$lane/server/scripts/service_gates_audit.py" image-tag \
        "$base_rust_image_id" "$lane/server/scripts/service-gates-rust.Dockerfile" \
        "$lane/server/rust-toolchain.toml")
    if ! timeout 10 docker image inspect "$rust_image" >/dev/null 2>&1; then
        [[ ! -L $lock_dir ]] || { echo "Linked audit receipt directory: $lock_dir" >&2; return 1; }
        mkdir -p -m 0700 "$lock_dir"
        [[ ! -L $lock_dir/rust-image.lock ]] || { echo "Linked rust image lock: $lock_dir/rust-image.lock" >&2; return 1; }
        (
            flock -x 8
            if ! timeout 10 docker image inspect "$rust_image" >/dev/null 2>&1; then
                ctx=$work/rust-image-ctx
                trap 'if [[ -d $ctx ]]; then mkdir -p "$root/.Trash/$run" && mv -- "$ctx" "$root/.Trash/$run/rust-image-ctx"; fi' EXIT
                mkdir -p -m 0700 "$ctx"
                cp -- "$lane/server/scripts/service-gates-rust.Dockerfile" "$ctx/Dockerfile"
                cp -- "$lane/server/rust-toolchain.toml" "$ctx/rust-toolchain.toml"
                timeout -k 5 300 docker build --pull=false \
                    --build-arg "BASE_IMAGE=$base_rust_image" \
                    --build-arg "RUST_TOOLCHAIN=$rust_toolchain" \
                    -t "$rust_image" -f "$ctx/Dockerfile" "$ctx"
            fi
        ) 8>"$lock_dir/rust-image.lock"
    fi
    rust_image_id=$(timeout 10 docker image inspect --format '{{.Id}}' "$rust_image")
    [[ $rust_image_id =~ ^sha256:[0-9a-f]{64}$ ]]
}

run_gate_quality() {
    if [[ $role == audit ]]; then
        echo 'Running full Linux quality audit (receipt reuse disabled for --linux-audit).'
        check_gate_quality
        return
    fi
    local receipt_dir=$root/audit-receipts pre_key top
    local -a audit_args=(
        --scope linux-gate-clippy
        --root "$lane"
        --receipt-dir "$receipt_dir"
        --cargo-home "$lane/cargo"
        --rust-image "$rust_image"
        --rust-image-id "$rust_image_id"
        --flag=--clippy-assembled
    )
    if [[ ${CHECKLIST_GATE_STRICT:-false} == true ]]; then
        audit_args+=(--flag=--strict-clippy)
    fi
    while IFS= read -r top; do
        [[ -n $top ]] && audit_args+=(--mount-top "$top")
    done <<< "$mount_tops"
    if python3 -B "$lane/server/scripts/service_gates_audit.py" verify "${audit_args[@]}"; then
        return 0
    fi
    pre_key=$(python3 -B "$lane/server/scripts/service_gates_audit.py" key "${audit_args[@]}")
    check_gate_quality
    python3 -B "$lane/server/scripts/service_gates_audit.py" record \
        "${audit_args[@]}" --run-id "$run" --expected-key "$pre_key" \
        --trash-dir "$root/.Trash/$run/retired-audit-receipts"
}

pg_image=postgres:19.0-alpine
garage_image=dxflrs/garage:v2.6.0
ensure_rust_image
if [[ $role == build ]]; then configure_gates "${all_gates[@]}"; fi
if [[ $role != test ]]; then run_gate_quality; fi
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
admin_port=$((20100 + slot - 1))
echo "Service gate slot $slot loopback ports: PostgreSQL $pg_port, S3 $s3_port, Garage RPC $rpc_port."

cargo_env=(
    -e CARGO_HOME=/scratch/cargo -e CARGO_BUILD_JOBS=8 -e CARGO_TERM_COLOR=never
    -e RUSTUP_DIST_SERVER=http://127.0.0.1:1 -e RUSTUP_UPDATE_ROOT=http://127.0.0.1:1
    -e SQLX_OFFLINE=true -e "RUSTUP_TOOLCHAIN=${rust_toolchain:-1.96.0}"
)
if [[ -n ${CHECKLIST_3I_PARITY_SCOPE:-} ]]; then
    cargo_env+=(-e "CHECKLIST_3I_PARITY_SCOPE=$CHECKLIST_3I_PARITY_SCOPE")
fi
if [[ -n ${CHECKLIST_3I_CASES:-} ]]; then
    cargo_env+=(-e "CHECKLIST_3I_CASES=$CHECKLIST_3I_CASES")
fi
if [[ ${CHECKLIST_GATE_SKIP_S5:-0} == 1 ]]; then
    cargo_env+=(-e CHECKLIST_GATE_SKIP_S5=1)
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
    # Bulk PostgreSQL data goes to the HDD scratch volume when this user can
    # write it (CL-775); durability stays on for has_durable_pg gates.
    pg_settings=()
    pg_initdb_env=()
    if pgdata_bulk=$(python3 -B "$lane/server/scripts/disposable_caps.py" bulk-dir gates); then
        mkdir -p -m 0700 "$pgdata_bulk/runs/$run"
        pgdata=$pgdata_bulk/runs/$run/pgdata
        pg_storage=hdd-bulk
    else
        echo 'PostgreSQL data stays on the SSD scratch (no writable HDD bulk root).' >&2
        pgdata_bulk=
        pgdata=$work/pgdata
        pg_storage=ssd-scratch
    fi
    if ! printf '%s\n' "$pgdata" >&7; then echo "Could not note the PostgreSQL data of $name." >&2; exit 1; fi
    mkdir -m 0755 "$pgdata"
    if ! $has_durable_pg; then
        pg_text=$(python3 -B "$lane/server/scripts/disposable_caps.py" pg-args)
        mapfile -t pg_settings <<< "$pg_text"
        pg_initdb_env=(-e POSTGRES_INITDB_ARGS=--no-sync)
        pg_durability=off
    else
        pg_durability=default
    fi
    echo "PostgreSQL data: $pgdata ($pg_storage); durability settings: ${pg_settings[*]:-default}."
    create_container 4096m --role pg --name "$pg" --network "$network" \
        --tmpfs /var/lib/postgresql -v "$pgdata:/fixture-pg" -e PGDATA=/fixture-pg/data \
        -e POSTGRES_HOST_AUTH_METHOD=trust "${pg_initdb_env[@]}" \
        -e POSTGRES_DB=checklist_2b "$pg_image" -c listen_addresses=127.0.0.1 -p "$pg_port" \
        "${pg_settings[@]}"
    timeout -k 2 30 docker start "$pg" >/dev/null
    memory_services+=("$pg")
    fixture_network=container:$pg
    if $has_s5; then
        pg_id=$(timeout 10 docker inspect --type container --format '{{.Id}}' "$pg")
        [[ $pg_id =~ ^[0-9a-f]{64}$ ]]
        fixture_network=container:$pg_id
    fi

    # Check the final PostgreSQL listener from inside its own container, after the
    # entrypoint's socket-only initialization server has stopped.
    until_ready 120 timeout 3 docker exec "$pg" pg_isready -q -h 127.0.0.1 -p "$pg_port" -U postgres -d checklist_2b ||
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
    utilities=(pg_dump pg_restore)
    if $has_s5 || $has_pg_cluster_tools; then utilities+=(psql); fi
    if $has_pg_cluster_tools; then utilities+=(pg_basebackup pg_ctl postgres); fi
    timeout -k 2 15 docker exec "$pg" sh -ec '
        for utility; do
            tool=$(command -v "$utility")
            printf "%s\n" "$tool"
            ldd "$tool"
        done |
            awk '"'"'$1 ~ /^\// { print substr($1,2) }
                $2 == "=>" && $3 ~ /^\// { print substr($3,2) }'"'"' |
            sort -u | tar -C / -chf - -T -
    ' -- "${utilities[@]}" | tar -xf - -C "$pg_tools"
    if $has_pg_cluster_tools; then
        timeout -k 2 15 docker exec "$pg" tar -C / -chf - \
            usr/local/share/postgresql usr/local/lib/postgresql | tar -xf - -C "$pg_tools"
    fi
    loaders=("$pg_tools"/lib/ld-musl-*.so.1)
    [[ ${#loaders[@]} == 1 && -f ${loaders[0]} ]]
    loader=${loaders[0]##*/}
    if $has_pg_cluster_tools; then
        pg_bin=$(timeout 5 docker exec "$pg" sh -c 'command -v postgres')
        [[ $pg_bin == /* && -f $pg_tools$pg_bin ]]
        mv "$pg_tools$pg_bin" "$pg_tools$pg_bin.real"
        cat > "$pg_tools$pg_bin" <<SCRIPT
#!/bin/sh
exec /pg19/lib/$loader --library-path /pg19/lib:/pg19/usr/lib:/pg19/usr/local/lib /pg19$pg_bin.real "\$@"
SCRIPT
        chmod 700 "$pg_tools$pg_bin"
    fi
    for utility in "${utilities[@]}"; do
        tool=$(timeout 5 docker exec "$pg" sh -c 'command -v "$1"' -- "$utility")
        [[ $tool == /* && -f $pg_tools$tool ]]
        if [[ $utility == postgres ]]; then
            cat > "$pg_tools/bin/postgres" <<SCRIPT
#!/bin/sh
exec /pg19$tool "\$@"
SCRIPT
        else
            cat > "$pg_tools/bin/$utility" <<SCRIPT
#!/bin/sh
exec /pg19/lib/$loader --library-path /pg19/lib:/pg19/usr/lib:/pg19/usr/local/lib /pg19$tool "\$@"
SCRIPT
        fi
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
if [[ -n ${root_gates[*]-} ]] || $has_move_admin; then
    [[ $role != single ]] || { echo 'Private root fixtures require prebuilt tests.' >&2; exit 2; }
    cargo_env+=(-e "CHECKLIST_GATE_USER=$gate_user" -e "CHECKLIST_GATE_ASSEMBLIES=${root_gates[*]-}")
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
if $has_s5; then prepare_s5_scratch; fi

prepare_move_admin() {
    local token=/run/checklist-gate-garage-admin
    # This bearer value is public fixture data. The listener is reachable only
    # from the private network namespace shared with the disposable database.
    printf '%s\n' checklist-service-gates-fixture > "$work/garage-admin-token"
    chmod 600 "$work/garage-admin-token"
    cat >> "$work/garage.toml" <<CONFIG
[admin]
api_bind_addr = "127.0.0.1:$admin_port"
admin_token_file = "$token"
CONFIG
    local bind="type=bind,src=$work/garage-admin-token,dst=$token,readonly"
    garage_mounts+=(--mount "$bind")
    cargo_mounts+=(--mount "$bind")
    cargo_env+=(-e "CHECKLIST_MOVE_FIXTURE_GARAGE_ADMIN=http://127.0.0.1:$admin_port"
        -e "CHECKLIST_MOVE_FIXTURE_GARAGE_ADMIN_TOKEN_FILE=$token")
}

if $has_s3; then
    cat > "$work/garage.toml" <<CONFIG
metadata_dir = "/var/lib/garage/meta"
data_dir = "/var/lib/garage/data"
db_engine = "sqlite"
replication_factor = 1
rpc_bind_addr = "127.0.0.1:$rpc_port"
rpc_public_addr = "127.0.0.1:$rpc_port"
CONFIG
    garage_mounts=(--tmpfs /var/lib/garage)
    if $has_s5; then
        printf '%s\n' 'metadata_fsync = true' 'data_fsync = true' >> "$work/garage.toml"
        garage_mounts=(--mount "type=bind,src=$work-s5/scratch/garage,dst=/var/lib/garage")
    fi
    cat >> "$work/garage.toml" <<CONFIG
[s3_api]
s3_region = "us-east-1"
api_bind_addr = "127.0.0.1:$s3_port"
CONFIG
    if $has_move_admin; then prepare_move_admin; fi
    # Use a public synthetic RPC value and the existing suite's public S3
    # fixture values. Keep all three out of command output.
    GARAGE_RPC_SECRET=$(printf '%064x' 1) create_container \
        512m --role garage --name "$garage" --network "$fixture_network" \
        -e GARAGE_RPC_SECRET -e RUST_LOG=off \
        "${garage_mounts[@]}" -v "$work/garage.toml:/etc/garage.toml:ro" "$garage_image_id" /garage server
    timeout -k 2 30 docker start "$garage" >/dev/null
    memory_services+=("$garage")
    garage_cli() { timeout 10 docker exec "$garage" /garage "$@"; }
    until_ready 30 timeout 3 docker exec "$garage" /garage status >/dev/null 2>&1 ||
        { echo 'Garage readiness timed out.' >&2; exit 1; }
    node=$(garage_cli node id -q)
    garage_cli layout assign -z test -c 1G "${node%%@*}" >/dev/null 2>&1
    garage_cli layout apply --version 1 >/dev/null 2>&1

    suite="$lane/server/crates/checklist-transfer-edge/src/transfer_edge/qualification/mod.rs"
    check_host_input "${suite#"$lane/"}" || { echo "Unsafe service-gate host input: $suite" >&2; exit 1; }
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
    buckets=("$(fixture_constant EXPORTS)")
    if [[ ${CHECKLIST_3I_CASES:-} != "$s5_case" ]]; then
        buckets+=("$(fixture_constant MANAGED)")
    fi
    for bucket in "${buckets[@]}"; do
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
    if $has_s5; then start_s5_durability; fi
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

create_container 6g --role runner --name "$cargo" --network "$fixture_network" --cgroupns private \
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
        if [[ -n ${CHECKLIST_MOVE_FIXTURE_GARAGE_ADMIN_TOKEN_FILE:-} ]] && ! python3 -B -c "import boto3" 2>/dev/null; then
            timeout -k 5 90 apt-get -qq update
            DEBIAN_FRONTEND=noninteractive timeout -k 5 90 apt-get -qq install -y --no-install-recommends python3-boto3
        fi
        if [[ -v CHECKLIST_4B_PG_TOOLS ]]; then
            "${CHECKLIST_4B_PG_TOOLS}/pg_dump" --version
            "${CHECKLIST_4B_PG_TOOLS}/pg_restore" --version
        fi
        helper_targets=()
        if [[ ! -v CHECKLIST_GATE_PREBUILT ]]; then
            if [[ -v CHECKLIST_5B_SHIM ]]; then helper_targets+=(--bin checklist); fi
            if [[ -v CHECKLIST_5B_TEST_SHIM ]]; then helper_targets+=(--example checklist-stdio-fixture); fi
            if [[ -v CHECKLIST_TEST_S3_EDGE_BIN ]]; then helper_targets+=(--bin checklist-transfer-edge); fi
            if [[ -v CHECKLIST_3I_SERVER ]]; then helper_targets+=(--bin checklist-server); fi
            if (( ${#helper_targets[@]} )); then
                time cargo build --locked --workspace \
                    --features checklist-dev-features/difftest-fixture "${helper_targets[@]}"
            fi
        fi
        difftest_features=checklist-dev-features/difftest-fixture
        if [[ -v CHECKLIST_3I_NATIVE_COMPONENT ]]; then
            difftest_features+=,checklist-difftest/assembled-3i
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
                    -p checklist-dev-features --features checklist-dev-features/difftest-fixture \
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
        if [[ ${CHECKLIST_GATE_SKIP_S5:-0} == 1 ]]; then
            case_filters+=(--skip s5::s5_move_and_catalog)
        fi
        if [[ -v CHECKLIST_3I_SERVER ]]; then
            fixture=crates/checklist-transfer-edge/src/transfer_edge/qualification/mod.rs
            umask 077
            sed -n "s/^const KEY: &str = \"\([^\"]*\)\";$/\1/p" "$fixture" > "$CHECKLIST_3I_S3_ACCESS_FILE"
            sed -n "s/^const SECRET: &str = \"\([^\"]*\)\";$/\1/p" "$fixture" > "$CHECKLIST_3I_S3_SECRET_FILE"
            [[ -s $CHECKLIST_3I_S3_ACCESS_FILE && -s $CHECKLIST_3I_S3_SECRET_FILE ]]
            difftest_features=checklist-dev-features/difftest-fixture,checklist-difftest/assembled-3i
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
        time cargo test --locked --no-fail-fast -p checklist-difftest -p checklist-dev-features \
            --features "$difftest_features" "$@" -- --nocapture "${test_threads[@]}" "${case_filters[@]}"
    ' -- "${test_flags[@]}"
runner=(timeout -k 5 1050 docker start --attach "$cargo")
if [[ $role != single ]]; then
    # Libtest writes part of each case line before it has a result. Forward
    # complete lines so concurrent groups cannot splice parsed output together.
    runner=(bash -o pipefail -c '"$@" 2>&1 | awk "{ print; fflush() }"' -- "${runner[@]}")
fi
cargo_started=true
test_started=$SECONDS
if $has_db && [[ $role != single ]]; then
    : > "$work/batches-done"
    watch_fixture_batches </dev/null &
    fixture_watch=$!
fi
if $has_s3; then
    host_runner=server/crates/checklist-difftest/tests/s3_backend/run-with-garage-log-check.sh
    check_host_input "$host_runner" || { echo "Unsafe service-gate host input: $host_runner" >&2; exit 1; }
    bash "$lane/$host_runner" \
        "$garage" "${runner[@]}" </dev/null &
else
    "${runner[@]}" </dev/null &
fi
# A foreground Docker client can defer Bash's signal trap until Cargo exits.
# Waiting on the child lets the trap stop the containers immediately instead.
test_status=0
wait "$!" || test_status=$?
test_elapsed=$((SECONDS - test_started))
exit "$test_status"
