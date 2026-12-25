#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."

# Keep the Rust candidate digest stable. The quality sidecar travels separately
# because the Swift reference driver can supply its captured Rust archive.
source_snapshot() {
    # The media-inspection fixtures are git-ignored, but tests read them at compile time.
    { git -C .. ls-files -z --cached --others --exclude-standard
      git -C .. ls-files -z --others --ignored --exclude-standard -- \
          server/crates/checklist-store-media-inspection/fixtures; } |
        python3 -B -c '
from hashlib import file_digest, sha256
import io
import json
import os
from pathlib import Path, PurePosixPath
import stat
import sys
import tarfile

sys.path.insert(0, "scripts")
from affected_inputs import discover

mode, references, expected = sys.argv[1:]
names = sorted(set(sys.stdin.buffer.read().split(b"\0")) - {b""})
digest = sha256()
audit = mode.startswith("audit-")
scan = audit or mode == "inputs"
quality_buffer = io.BytesIO() if mode == "audit-pack" else None
archive = tarfile.open(fileobj=quality_buffer or sys.stdout.buffer, mode="w|") if mode.endswith("pack") else None
root = Path.cwd().parent
audit_directories = (b"quality/", b"apps/macos/Sources/", b"apps/macos/Tests/",
                     b"Sources/", b"Tests/", b"Packages/ChecklistShared/")
audit_files = {b"docs/server/architecture.md", b"apps/macos/Package.swift", b"Package.swift", b"Package.resolved"}

def server_input(name):
    return name.startswith(b"server/") and not name.startswith(b"server/target/")

def source_text(name):
    return name.endswith((b".rs", b"/Cargo.toml"))

def update_hash(target, name, payload, link=False):
    if link:
        target.update(b"\xff")
    target.update(len(name).to_bytes(8, "big"))
    target.update(name)
    target.update(sha256(payload).digest())

def emit(name, payload, member):
    link = member.issym()
    update_hash(digest, name, payload, link)
    if archive:
        member.size = 0 if link else len(payload)
        archive.addfile(member, None if link else io.BytesIO(payload))

def local_entry(path):
    folder = root
    try:
        for name in path.relative_to(root).parts[:-1]:
            folder /= name
            if not stat.S_ISDIR(folder.lstat().st_mode):
                return None
        return path.lstat()
    except FileNotFoundError:
        return None

captured = Path(references) / "candidate.tar" if references else None
has_capture = captured and captured.is_file() and not captured.is_symlink()
manifest = json.loads((captured.parent / "manifest.json").read_bytes()) if has_capture else {}
recorded_quality = manifest.get("quality_inputs_sha256")
live_pair = sha256() if audit and has_capture and recorded_quality is None else None
def captured_members():
    # Keep the pair on the exact Rust bytes observed by the fixed Swift lane
    # even when another package updates the shared checkout after capture.
    with captured.open("rb") as candidate_file:
        if file_digest(candidate_file, "sha256").hexdigest() != manifest["candidate_archive_sha256"]:
            sys.exit("Captured 3I source archive checksum mismatch")
    with tarfile.open(captured, "r") as source:
        prior = b""
        for member in source:
            name = os.fsencode(member.name)
            path = PurePosixPath(member.name)
            if not (member.isfile() or member.issym()) or name <= prior or len(path.parts) < 2 or (
                path.parts[0] != "server" or path.parts[1] == "target"
                or ".." in path.parts or path.as_posix() != member.name
            ):
                sys.exit("Invalid captured 3I source archive")
            prior = name
            if member.issym():
                yield name, os.fsencode(member.linkname), member
            else:
                with source.extractfile(member) as file:
                    yield name, file.read(), member

if mode == "pack" and has_capture:
    for name, payload, member in captured_members():
        emit(name, payload, member)

external_payloads = {}
if scan:
    rust = {}
    if has_capture:
        for name, payload, member in captured_members():
            if member.isfile() and (source_text(name) or name == b"server/scripts/check-quality.sh"):
                rust[os.fsdecode(name)] = payload
        if not rust.pop("server/scripts/check-quality.sh", None):
            sys.exit("Captured Rust source predates the quality checker. Recapture the paired candidate.")
    else:
        for name in names:
            if server_input(name) and source_text(name):
                path = root / os.fsdecode(name)
                info = local_entry(path)
                if info and stat.S_ISREG(info.st_mode):
                    rust[os.fsdecode(name)] = path.read_bytes()
    known = {os.fsdecode(name) for name in names}
    def read_external(name, origin):
        path = root / name
        info = local_entry(path)
        if name not in known or not info or not stat.S_ISREG(info.st_mode):
            raise ValueError(f"Missing or excluded Rust build input {name} (referenced by {origin})")
        external_payloads[os.fsencode(name)] = path.read_bytes()
        return external_payloads[os.fsencode(name)]

    try:
        inputs = discover(rust, known, read_external)
    except ValueError as error:
        sys.exit(str(error))
    if mode == "inputs":
        for name, origins in inputs.items():
            print(name, ", ".join(sorted(origins)), sep="\t")
        sys.exit(0)

for name in names:
    is_server = server_input(name)
    if audit and not (is_server and live_pair is not None or name in audit_files
                      or name.startswith(audit_directories) or name in external_payloads):
        continue
    if not audit and (not is_server or mode == "pack" and has_capture):
        continue
    path = root / os.fsdecode(name)
    info = local_entry(path)
    if not info or not (stat.S_ISREG(info.st_mode) or stat.S_ISLNK(info.st_mode)):
        continue
    member = tarfile.TarInfo(os.fsdecode(name))
    member.mode = stat.S_IMODE(info.st_mode)
    if stat.S_ISLNK(info.st_mode):
        member.type = tarfile.SYMTYPE
        member.linkname = os.readlink(path)
        payload = os.fsencode(member.linkname)
    else:
        payload = external_payloads.get(name)
        if payload is None:
            payload = path.read_bytes()
    if audit and is_server:
        update_hash(live_pair, name, payload, member.issym())
        continue
    emit(name, payload, member)
candidate = digest.hexdigest()
if audit:
    if recorded_quality is not None and recorded_quality != candidate:
        sys.exit("Captured quality inputs changed. Recapture the paired candidate.")
    if live_pair is not None and live_pair.hexdigest() != manifest.get("candidate"):
        sys.exit("Paired Rust source changed and its capture has no quality digest. Recapture the paired candidate.")
    if live_pair is not None and mode == "audit-digest":
        print("Paired capture has no quality digest. Checking current quality inputs against the matching Rust checkout.", file=sys.stderr)
if mode.endswith("digest"):
    print(candidate)
elif mode == "audit-pack":
    if candidate != expected:
        sys.exit("Quality inputs changed before upload.")
    manifest = {os.fsdecode(name): sha256(payload).hexdigest() for name, payload in external_payloads.items()}
    payload = json.dumps(manifest, sort_keys=True).encode()
    marker = tarfile.TarInfo(".gate-build-inputs.json")
    marker.size = len(payload)
    archive.addfile(marker, io.BytesIO(payload))
    archive.close()
    sys.stdout.buffer.write(quality_buffer.getbuffer())
elif expected and candidate != expected:
    sys.exit(f"3I source changed: sent {candidate}, expected {expected}")
elif archive:
    if references:
        for name in ("manifest.json", "3A-result.json", "catalog.json"):
            path = Path(references) / name
            if path.is_file() and not path.is_symlink():
                archive.add(path, arcname=f"reference/{name}", recursive=False)
    archive.close()
' "$1" "${2:-}" "${3:-}"
}

# These functions run together in the remote SSH shell. The worker script is
# passed as an argument so every group runs the same runner on the same upload.
gate_groups() {
    local limit=$1
    shift
    run_gate_planner pack --slots "$limit" -- "$@"
}

run_gate_planner() {
    if [[ -n ${CHECKLIST_GATE_PLANNER:-} ]]; then
        python3 -B -c "$CHECKLIST_GATE_PLANNER" "$@"
        return
    fi
    local candidate
    for candidate in service_gates_plan.py scripts/service_gates_plan.py server/scripts/service_gates_plan.py; do
        if [[ -f $candidate ]]; then
            python3 -B "$candidate" "$@"
            return
        fi
    done
    echo 'Missing service_gates_plan.py helper.' >&2
    return 1
}

start_gate_group() {
    local worker_run=$1 role=$2 group=$3
    shift 3
    local -a selected
    read -ra selected <<< "$group"
    mkdir -p "$root/runs/$worker_run"
    launching_worker=true
    bash -c "$worker_source" -- "$root" "$worker_run" "$shared" "$role" "${selected[@]}" -- "$@" </dev/null &
    last_worker=$!
    active_workers[$last_worker]=1
    launching_worker=false
    if (( stop_requested != 0 )); then exit "$stop_requested"; fi
}

wait_for_gate_build() {
    local worker=$1 ready=$2 deadline=$((SECONDS + $3))
    while [[ ! -f $ready ]]; do
        if ! kill -0 "$worker" 2>/dev/null; then
            wait "$worker" || return "$?"
            echo 'The service-gate build exited without publishing its executables.' >&2
            return 1
        fi
        if (( SECONDS >= deadline )); then
            echo 'The service-gate build did not publish executables before the deadline.' >&2
            return 1
        fi
        sleep 1
    done
}

reap_one_worker() {
    local pid result=0
    if (( BASH_VERSINFO[0] > 5 || (BASH_VERSINFO[0] == 5 && BASH_VERSINFO[1] >= 1) )); then
        wait -n -p pid "${!running_workers[@]}" || result=$?
    else
        for pid in "${!running_workers[@]}"; do break; done
        wait "$pid" || result=$?
    fi
    reaped_group=${running_workers[$pid]}
    unset "running_workers[$pid]" "active_workers[$pid]"
    reaped_status=$result
}

wait_for_gate_groups() {
    local status=0 result active_slots=$limit next_group=1 group worker
    local -a retry=()
    while (( next_group < ${#groups[@]} || ${#running_workers[@]} > 0 )); do
        while (( ${#running_workers[@]} < active_slots && next_group < ${#groups[@]} )); do
            start_gate_group "$parent_run-$((next_group + 1))" test "${groups[next_group]}"
            running_workers[$last_worker]=$next_group
            next_group=$((next_group + 1))
        done
        (( ${#running_workers[@]} > 0 )) || break
        reap_one_worker
        if (( reaped_group > 0 && reaped_status == 75 )); then
            retry+=("$reaped_group")
            active_slots=${#running_workers[@]}
            if (( active_slots < 1 )); then active_slots=1; fi
        elif (( reaped_status != 0 && status == 0 )); then
            status=$reaped_status
        fi
    done
    # If fewer slots were free, reuse a released slot for the groups that
    # could not acquire a lease. Each retry still uses the published build.
    for group in ${retry[@]+"${retry[@]}"}; do
        start_gate_group "$parent_run-$((group + 1))-retry" test "${groups[group]}"
        worker=$last_worker
        result=0
        wait "$worker" || result=$?
        unset "active_workers[$worker]"
        if (( result == 75 )); then
            echo 'Another service-gate run owns the warm workspace.' >&2
            result=1
        fi
        if (( status == 0 )); then status=$result; fi
    done
    return "$status"
}

print_group_summary() {
    [[ -d $shared/group-reports ]] || return 0
    run_gate_planner summarize "$shared/group-reports"
}

stop_gate_run() {
    if $launching_worker; then stop_requested=$1; else exit "$1"; fi
}

retire_gate_run() {
    local status=$? root=$1 run=$2 shared=$1/runs/$2 child archive
    trap - EXIT
    trap '' HUP INT TERM
    for child in "${!active_workers[@]}"; do kill -TERM "$child" 2>/dev/null || true; done
    wait || true
    mkdir -p "$root/.Trash/$run"
    if [[ -d $shared/artifacts ]]; then
        mv "$shared/artifacts" "$root/.Trash/$run/artifacts"
    fi
    if [[ -d $shared/group-reports ]]; then
        mv "$shared/group-reports" "$root/.Trash/$run/group-reports"
    fi
    for archive in source quality; do
        if [[ -f $shared/$archive.tar ]]; then
            mv "$shared/$archive.tar" "$root/.Trash/$run/$archive.tar"
        fi
    done
    exit "$status"
}

split_s5_cases() {
    local gate cases case_name remaining=
    local -a filtered=()
    [[ ${CHECKLIST_3I_CASES:-} != "$s5_case" ]] || return 0
    for gate; do
        [[ $gate == scenarios ]] || continue
        cases=,${CHECKLIST_3I_CASES:-$s5_case},
        [[ $cases == *,"$s5_case",* ]] || return 0
        IFS=, read -ra filtered <<< "${CHECKLIST_3I_CASES:-}"
        for case_name in ${filtered[@]+"${filtered[@]}"}; do
            [[ $case_name == "$s5_case" ]] || remaining+=${remaining:+,}$case_name
        done
        export CHECKLIST_3I_CASES="$remaining" CHECKLIST_GATE_SKIP_S5=1
        split_s5=true
        return 0
    done
}

run_isolated_s5() {
    local suffix=$1 worker status=0
    CHECKLIST_3I_CASES=$s5_case CHECKLIST_GATE_SKIP_S5=0 \
        start_gate_group "$parent_run-s5$suffix" test scenarios
    worker=$last_worker
    wait "$worker" || status=$?
    unset "active_workers[$worker]"
    return "$status"
}

run_gate_groups() {
    root=$1 parent_run=$2 worker_source=$3 shared=$1/runs/$2
    shift 3
    local limit=${CHECKLIST_SERVICE_GATE_SLOTS:-3}
    local lease_wait=${CHECKLIST_SERVICE_GATE_LEASE_WAIT_SECONDS:-10}
    local group last_worker= reaped_group=0 reaped_status=0
    local -a groups=()
    local -A running_workers=()
    local exact_parity=false split_s5=false status=0 s5_status=0 s5_case=s5::s5_move_and_catalog
    if [[ ${1:-} == --linux-audit ]]; then
        exec bash -c "$worker_source" -- "$root" "$parent_run" "$shared" audit --
    fi
    split_s5_cases "$@"
    # Publish the selected binaries together so exact cases can be resolved
    # from all their libtest inventories before any case starts.
    if [[ -n ${CHECKLIST_3I_CASES:-} && $1 == parity_* ]]; then
        exact_parity=true
        groups=("$*")
    elif (( $# > 1 )); then
        local planned
        planned=$(gate_groups "$limit" "$@") || return "$?"
        while IFS= read -r group; do
            [[ -n $group ]] && groups+=("$group")
        done <<< "$planned"
        if (( ${#groups[@]} == 0 )); then
            echo 'Service gate planner returned no groups.' >&2
            return 1
        fi
    fi
    if ! $exact_parity && [[ -z ${groups[1]:-} ]]; then
        local target
        groups=()
        for target; do
            case $target in
                catalog|catalog_scoped|harness|scenarios|parity_*|native_cli|native_desktop|move_verify|store_admission)
                    groups=("$*")
                    break ;;
            esac
        done
        if [[ -z ${groups[0]:-} ]]; then
            exec bash -c "$worker_source" -- "$root" "$parent_run" "$shared" single "$@" --
        fi
    fi

    active_workers=()
    launching_worker=false
    stop_requested=0
    trap 'retire_gate_run "$root" "$parent_run"' EXIT
    trap 'stop_gate_run 130' INT
    trap 'stop_gate_run 143' TERM
    trap 'stop_gate_run 129' HUP
    start_gate_group "$parent_run-1" build "${groups[0]}" "$@"
    running_workers[$last_worker]=0
    wait_for_gate_build "$last_worker" "$shared/ready" "$((lease_wait + 1710))"
    wait_for_gate_groups || status=$?
    if $split_s5; then
        run_isolated_s5 '' || s5_status=$?
        if (( s5_status == 75 )); then
            s5_status=0
            run_isolated_s5 -retry || s5_status=$?
        fi
        if (( status == 0 )); then status=$s5_status; fi
    fi
    print_group_summary || { if (( status == 0 )); then status=1; fi; }
    return "$status"
}

if [[ ${1:-} == --help || ${1:-} == -h ]]; then
    echo "Usage: $0 [--all | --base COMMIT | --candidate | --quality-input-digest | --build-inputs | --linux-audit [--strict-clippy]]"
    echo 'Run the affected PostgreSQL and Garage gates on Nalgrove.'
    echo 'CHECKLIST_SERVICE_GATE_SLOTS sets the number of slots (1 to 4, default 3).'
    echo 'Multiple gate targets share one build and run in parallel when slots are available.'
    exit 0
fi
if [[ $# == 1 && $1 == --quality-input-digest ]]; then
    source_snapshot audit-digest
    exit
fi
if [[ $# == 1 && $1 == --candidate ]]; then
    source_snapshot digest
    exit
fi
if [[ $# == 1 && $1 == --build-inputs ]]; then
    source_snapshot inputs "${CHECKLIST_3I_REFERENCE_DIR:-}"
    exit
fi
strict=false
case $#:${1:-}:${2:-} in
    0::|1:--all:|2:--base:*) selection=$(./scripts/affected.sh --mode test --service-gates "$@") ;;
    1:--linux-audit:|2:--linux-audit:--strict-clippy)
        selection=--linux-audit
        if [[ $# == 2 ]]; then strict=true; fi ;;
    *) echo "Usage: $0 [--all | --base COMMIT | --linux-audit [--strict-clippy]]" >&2; exit 2 ;;
esac
if [[ -z $selection ]]; then
    echo 'No affected service gates.'
    exit 0
fi
parity_targets=(parity_communication parity_media parity_projects parity_storage parity_storage_access parity_streams parity_workflow)
parity_only=false
case $selection in
    parity|parity_communication|parity_media|parity_projects|parity_storage|parity_storage_access|parity_streams|parity_workflow) parity_only=true ;;
esac
parity_scope=${CHECKLIST_3I_PARITY_SCOPE:-}
assembly_cases=${CHECKLIST_3I_CASES:-}
reference_dir=${CHECKLIST_3I_REFERENCE_DIR:-}
candidate=${CHECKLIST_3I_CANDIDATE:-}
if [[ $selection == --linux-audit ]]; then
    parity_scope= assembly_cases= reference_dir= candidate=
fi
slots=${CHECKLIST_SERVICE_GATE_SLOTS:-3}
lease_wait=${CHECKLIST_SERVICE_GATE_LEASE_WAIT_SECONDS:-10}
if [[ ! $slots =~ ^[1-4]$ ]]; then
    echo 'The number of service gate slots must be between 1 and 4.' >&2
    exit 2
fi
if [[ ! $lease_wait =~ ^(0|[1-9][0-9]*)$ ]]; then
    echo 'The service gate lease wait must be a nonnegative integer.' >&2
    exit 2
fi
if (( ${#lease_wait} > 3 || lease_wait > 900 )); then lease_wait=900; fi
if [[ -n $parity_scope ]] && { ! $parity_only || [[ $parity_scope != core && $parity_scope != media-storage ]]; }; then
    echo 'CHECKLIST_3I_PARITY_SCOPE requires a parity-only run and a value of core or media-storage.' >&2
    exit 2
fi
if [[ -n $assembly_cases && ( ! $selection =~ ^[[:alnum:]_]+$ || ! $assembly_cases =~ ^[[:alnum:]_:]+(,[[:alnum:]_:]+)*$ ) ]]; then
    echo 'CHECKLIST_3I_CASES requires one supported gate and comma-separated exact case names.' >&2
    exit 2
fi
if [[ -n $candidate && ! $candidate =~ ^[0-9a-f]{64}$ ]]; then
    echo 'The service gate candidate must be a lowercase SHA-256 digest.' >&2
    exit 2
fi
if [[ $selection != --linux-audit && ( -n $reference_dir || -n ${CHECKLIST_3I_REQUIRE_REFERENCE:-} ) ]]; then
    if [[ ! $candidate =~ ^[0-9a-f]{64}$ || ! -f $reference_dir/manifest.json ]] || { [[ $selection != catalog ]] && ! $parity_only; }; then
        echo 'A paired 3I run needs catalog or a parity selector, a SHA-256 candidate and a reference manifest.' >&2
        exit 2
    fi
    artifact=3A-result.json
    [[ $selection != catalog ]] || artifact=catalog.json
    if [[ ! -f $reference_dir/$artifact || -L $reference_dir/$artifact || -L $reference_dir/manifest.json ]]; then
        echo "A paired $selection run requires a regular $artifact." >&2
        exit 2
    fi
fi

gates=()
seen=' '
while IFS= read -r gate; do
    candidates=("$gate")
    if [[ $gate == parity ]]; then candidates=("${parity_targets[@]}"); fi
    for target in "${candidates[@]}"; do
        if [[ $seen == *" $target "* ]]; then continue; fi
        seen+="$target "
        gates+=("$target")
    done
done <<< "$selection"
if [[ $selection != --linux-audit ]]; then
    bash scripts/service-gates-remote.sh --check "${gates[@]}"
fi

started=$SECONDS
root=/srv/scratch/checklist-gates
run=$(python3 -B -c 'import uuid; print(uuid.uuid4())')
remote=(ssh -o BatchMode=yes -o ConnectTimeout=8 -o ServerAliveInterval=10 -o ServerAliveCountMax=3)
bounded() { perl -e 'alarm shift; exec @ARGV or die $!' "$@"; }

# Resolve missing external inputs before compiling or contacting the NAS.
audit_digest=$(source_snapshot audit-digest "$reference_dir")
if [[ $selection != --linux-audit ]]; then
    caller_receipt_dir=${CARGO_TARGET_DIR:-${CARGO_BUILD_TARGET_DIR:-$PWD/target}}/checklist-quality-receipts
    if [[ -z $reference_dir ]] && python3 -B scripts/service_gates_audit.py verify \
        --scope source-only --root .. --receipt-dir "$caller_receipt_dir" \
        --audit-digest "$audit_digest" --flag=--source-only; then
        :
    else
        caller_audit_key=
        if [[ -z $reference_dir ]]; then
            caller_audit_key=$(python3 -B scripts/service_gates_audit.py key \
                --scope source-only --root .. --audit-digest "$audit_digest" \
                --flag=--source-only) || caller_audit_key=
        fi
        bounded 600 ./scripts/check-quality.sh --source-only
        if [[ -n $caller_audit_key ]]; then
            python3 -B scripts/service_gates_audit.py record \
                --scope source-only --root .. --receipt-dir "$caller_receipt_dir" \
                --audit-digest "$audit_digest" --run-id "$run" \
                --expected-key "$caller_audit_key" --flag=--source-only ||
                echo 'Warning: could not record source-only audit receipt.' >&2
        fi
    fi
fi

echo "Nalgrove gate run $run: ${gates[*]}"
if [[ -n $candidate ]]; then
    echo "Source snapshot: $candidate"
fi
# Ship working-tree sources, including untracked inputs from pending packages.
# Exclude ignored build outputs and omit locally deleted paths.
quality_receiver=$'from pathlib import Path
import shutil, sys
first = sys.stdin.buffer.read(1)
if not first:
    sys.exit(1)
path = Path(sys.argv[1])
path.parent.mkdir(parents=True, exist_ok=True)
with path.open("xb") as file:
    file.write(first)
    shutil.copyfileobj(sys.stdin.buffer, file)'
printf -v quality_upload 'umask 077; python3 -c %q %q' "$quality_receiver" "$root/runs/$run/quality.tar"
source_snapshot audit-pack "$reference_dir" "$audit_digest" |
    bounded 60 "${remote[@]}" -T Nalgrove "$quality_upload"
source_snapshot pack "$reference_dir" "$candidate" |
    bounded 60 "${remote[@]}" -T Nalgrove \
        "umask 077; mkdir -p '$root/runs/$run' && cat > '$root/runs/$run/source.tar'"

# A remote terminal sends Ctrl-C to the remote process group and hangs it up
# if the SSH connection drops. The remote EXIT trap owns container cleanup.
dispatcher=$(declare -f gate_groups run_gate_planner start_gate_group wait_for_gate_build reap_one_worker wait_for_gate_groups print_group_summary stop_gate_run retire_gate_run split_s5_cases run_isolated_s5 run_gate_groups)
dispatcher+=$'\nset -euo pipefail\numask 077\nrun_gate_groups "$@"'
printf -v remote_command 'CHECKLIST_3I_PARITY_SCOPE=%q CHECKLIST_3I_CASES=%q CHECKLIST_3I_CANDIDATE=%q CHECKLIST_SERVICE_GATE_SLOTS=%q CHECKLIST_SERVICE_GATE_LEASE_WAIT_SECONDS=%q CHECKLIST_GATE_STRICT=%q CHECKLIST_GATE_PLANNER=%q bash -c %q -- %q %q %q' \
    "$parity_scope" "$assembly_cases" "$candidate" "$slots" "$lease_wait" "$strict" "$(cat scripts/service_gates_plan.py)" "$dispatcher" "$root" "$run" "$(cat scripts/service-gates-remote.sh)"
for gate in "${gates[@]}"; do printf -v remote_command '%s %q' "$remote_command" "$gate"; done
status=0
# Each wave has 1050 s for its tests and 120 s for a slow cleanup.
budget=$((2160 + lease_wait))
if [[ $selection != --linux-audit ]] && (( ${#gates[@]} > 1 )); then
    waves=$(python3 -B scripts/service_gates_plan.py waves --slots "$slots" -- "${gates[@]}")
    if (( waves > 1 || slots > 1 )); then
        budget=$((budget + waves * 1170))
    fi
fi
if [[ " ${gates[*]} " == *" scenarios "* && $assembly_cases != s5::s5_move_and_catalog
    && ,${assembly_cases:-s5::s5_move_and_catalog}, == *,s5::s5_move_and_catalog,* ]]; then
    budget=$((budget + 1170 + 2 * lease_wait))
fi
bounded "$budget" "${remote[@]}" -tt Nalgrove "$remote_command" || status=$?
echo "Service gates wall time (including upload): $((SECONDS - started))s"
exit "$status"
