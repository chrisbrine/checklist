from pathlib import Path
from shlex import quote
import json
import subprocess
import tarfile
import tempfile
import unittest


REMOTE = Path(__file__).with_name("service-gates-remote.sh").read_text()
LOCAL = Path(__file__).with_name("service-gates.sh").read_text()
# Run the real launch, traps and cleanup with no Docker or workspace writes.
LIFECYCLE = REMOTE[REMOTE.index("\nstarted=$SECONDS"):REMOTE.index("\n# Use one subnet")]
ACQUISITION = REMOTE[REMOTE.index("\nstarted=$SECONDS"):REMOTE.index('\nmkdir -p "$lane/server"')]
INVENTORY_SHIM = r"""
import json
import subprocess
import sys
from unittest.mock import patch

scenario = sys.argv.pop(1)
removed = sys.argv.pop()
slot, lane, _, current = sys.argv[1:]
round_number = 0

def docker(command, text):
    global round_number
    args = command[5:]
    if args == ['network', 'ls', '-q', '--no-trunc']:
        round_number += 1
        print(f'slot {slot} round {round_number}', file=sys.stderr)
        return f'bridge-{round_number}\n' if slot == '1' and scenario == 'networks' else ''
    if args == ['ps', '-aq', '--no-trunc']:
        if slot != '1' or removed == 'true':
            return ''
        if scenario == 'replacement':
            return 'vanishing\n' if round_number == 1 else 'new-holder\n'
        if scenario == 'inspect failure':
            return 'kept\n' if round_number == 1 else 'kept\nadded\n'
        if scenario == 'order':
            return 'first\nsecond\n' if round_number == 1 else 'second\nfirst\n'
        if scenario in ('stale', 'current conflict'):
            ids = ['current', 'foreign', 'other-slot']
            if scenario == 'stale' and removed == 'false':
                ids.append('old-stopped')
            return '\n'.join(ids)
        return 'kept\n'
    kind, verb, flag, _, *ids = args
    assert (verb, flag) == ('inspect', '--format'), args
    print(f'slot {slot} inspected {kind} {ids}', file=sys.stderr)
    if kind == 'network':
        return json.dumps([ids[0], 'foreign', None, None, ['198.51.100.0/24'], None, None])
    if ids == ['vanishing'] or scenario == 'inspect failure':
        raise subprocess.CalledProcessError(1, command)
    if scenario == 'incomplete':
        return ''
    mounts = {
        'mounts': [f'/unrelated/{round_number}'],
        'order': ['/unrelated/first', '/unrelated/second'],
        'replacement': [lane + '/server'],
    }.get(scenario, [])
    if scenario == 'order' and round_number == 2:
        ids.reverse()
        mounts.reverse()
    if scenario in ('stale', 'current conflict'):
        labels = {
            'current': (current, slot if scenario == 'current conflict' else '2'),
            'foreign': (None, None),
            'other-slot': ('checklist-gates-other', '3'),
            'old-stopped': ('checklist-gates-previous', '1'),
        }
        stamp = '2000-01-01T00:00:00Z'
        return '\n'.join(json.dumps([cid, '/' + cid, *labels[cid], 'none', [], [],
                                     '1', stamp, 'exited', stamp]) for cid in ids)
    if scenario in ('running test', 'young test'):
        stamp = '2000-01-01T00:00:00Z'
        finished = '9999-01-01T00:00:00Z' if scenario == 'young test' else stamp
        status = 'running' if scenario == 'running test' else 'exited'
        return json.dumps(['kept', '/holder', 'checklist-gates-fixture', slot, 'none', [], [],
                           '1', stamp, status, finished])
    return '\n'.join(json.dumps([cid, '/holder', None, None, 'none', mounts, [],
                                 None, None, 'running', None]) for cid in ids)

with patch.object(subprocess, 'check_output', docker):
    exec(sys.stdin.read(), {})
"""
ACQUISITION_STUB = r"""
set -euo pipefail
root=/srv/scratch/checklist-gates
slots=3
slot=0
role=single
lease_wait=10
run=11111111-1111-4111-8111-111111111111
name=checklist-gates-$run
network=$name-net
shared=$root/runs/$run
scenario=$1
mkdir() { :; }
flock() {
    if [[ $* == '-n 8' ]]; then
        printf 'startup lease slot %s\n' "$candidate_slot" >&3
        [[ $candidate_slot != 3 ]]
    else
        [[ $* == '-n -E 75 9' ]]
    fi
}
removed=false
date() {
    case "$*" in
        '-u +%s') printf '7200\n' ;;
        '-u -d 2000-01-01T00:00:00Z +%s') printf '0\n' ;;
        '-u -d 9999-01-01T00:00:00Z +%s') printf '10000\n' ;;
        *) return 99 ;;
    esac
}
sleep() {
    if [[ $scenario == stale ]]; then
        SECONDS=$((SECONDS + 1))
    else
        SECONDS=$((SECONDS + 10))
    fi
}
python3() {
    shift
    command python3 -B -c "$inventory_shim" "$scenario" "$@" "$removed"
}
stopped_inventory() {
    [[ $scenario == cross-slot ]] || return 0
    local old=checklist-gates-22222222-2222-4222-8222-222222222222
    printf '%064d|%s|%s|%s|%s\n' \
        1 "$old-pg" "$old" 2 exited \
        2 "$old-garage" "$old" 3 created \
        3 "$old-build" "$old" 2 running \
        4 "$name-pg" "$name" 2 exited \
        5 "$name-2-pg" "$name-2" 2 exited \
        6 foreign-pg "" 2 exited \
        7 "$old-cargo" "$old" 02 dead \
        8 "$old-quality" "$old" 4 exited \
        9 other-pg "$old" 2 exited \
        10 "$old-test" "$old" "" exited \
        11 "$old-young" "$old" 2 exited
}
timeout() {
    case $* in
        *'docker ps -a --no-trunc --filter label=checklist.service-gates.run '*)
            [[ $* == *'--filter label=org.checklist.test=1 --filter status=created --filter status=exited --filter status=dead --format '* ]] || return 99
            stopped_inventory ;;
        *'docker container inspect --format '*)
            case ${!#} in
                "$(printf '%064d' 1)") printf 'exited|2000-01-01T00:00:00Z|2000-01-01T00:00:00Z\n' ;;
                "$(printf '%064d' 11)") printf 'exited|2000-01-01T00:00:00Z|9999-01-01T00:00:00Z\n' ;;
                *) return 99 ;;
            esac ;;
        *'docker network create'*) printf 'bridge allocated for slot %s\n' "$slot" >&2 ;;
        *'docker container rm --volumes old-stopped')
            removed=true
            printf 'docker container rm --volumes old-stopped\n' >&3 ;;
        *"docker container rm --volumes $(printf '%064d' 1)")
            [[ $candidate_slot == 2 ]] || return 99
            printf 'docker container rm --volumes earlier-stopped-slot-2\n' >&3 ;;
        *) printf 'unexpected Docker command: %s\n' "$*" >&3; return 99 ;;
    esac
}
exec 3>&2
"""
DOCKER_STUB = r"""
set -euo pipefail
name=checklist-gates-control-flow
slot=1
runner_pid=$$
scenario=$1
owned=true
owned_network=false
stop_attempts=0

timeout() {
    while [[ $1 != docker ]]; do shift; done
    shift
    case $1 in
        create)
            if [[ $scenario == timeout ]]; then return 124; fi
            kill -INT "$runner_pid"
            sleep 0.2
            echo registered >&2
            ;;
        ps)
            [[ $* == *"label=checklist.service-gates.run=$name"* ]]
            echo listed >&2
            if [[ $scenario == interrupt ]] && kill -0 "$!" 2>/dev/null; then return 0; fi
            if $owned; then echo owned-id; fi
            ;;
        stop)
            [[ $* == 'stop -t 2 owned-id' ]]
            stop_attempts=$((stop_attempts + 1))
            echo "stop $stop_attempts" >&3
            if [[ $scenario == retry && $stop_attempts == 2 ]]; then
                owned=false
                return 0
            fi
            return 1
            ;;
        container)
            [[ $* == 'container rm --volumes owned-id' ]]
            if [[ $scenario == interrupt ]]; then owned=false; fi
            return 1
            ;;
        network)
            case $2 in
                ls)
                    [[ $* == *"label=checklist.service-gates.run=$name"* ]]
                    if $owned_network; then echo owned-network; fi
                    ;;
                rm)
                    [[ $* == 'network rm owned-network' ]]
                    echo 'network rm owned-network' >&3
                    owned_network=false
                    ;;
                *) return 99 ;;
            esac
            ;;
        compose)
            [[ $* == "compose -p $name -f - down -v --remove-orphans" ]]
            ;;
        *) return 99 ;;
    esac
}
exec 3>&2
"""


class ServiceGateCleanupTests(unittest.TestCase):
    def run_lifecycle(self, scenario, command):
        return subprocess.run(
            ["bash", "-c", f"{DOCKER_STUB}\n{LIFECYCLE}\n{command}", "--", scenario],
            stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, timeout=12,
        )

    def test_missing_peak_keeps_a_successful_gate_successful(self):
        result = self.run_lifecycle(
            "retry", "memory_services=(exited); container_peak() { return 1; }",
        )
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertIn("1 unavailable", result.stdout)
        self.assertIn("Disposable containers removed.", result.stdout)

    def test_interrupt_waits_for_registration_before_listing(self):
        result = self.run_lifecycle("interrupt", "create_container 6g --name cargo")
        self.assertEqual(result.returncode, 130, result.stdout)
        self.assertIn("registered\nService gate slot 1 peak memory:", result.stdout)
        self.assertIn("listed\nstop 1\nlisted\nDisposable containers removed.", result.stdout)

    def test_failed_stop_is_retried_while_an_owned_container_remains(self):
        result = self.run_lifecycle("retry", "exit 42")
        self.assertEqual(result.returncode, 42, result.stdout)
        self.assertIn("listed\nstop 1\nlisted\nstop 2\nlisted\nDisposable containers removed.", result.stdout)

    def test_timed_out_creation_cannot_confirm_cleanup_from_empty_listing(self):
        result = self.run_lifecycle("timeout", "owned=false; create_container 6g --name cargo")
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn("listed", result.stdout)
        self.assertIn("Could not verify container creation", result.stdout)
        self.assertNotIn("Disposable containers removed.", result.stdout)

    def test_only_the_run_network_is_removed_after_its_containers(self):
        result = self.run_lifecycle("retry", "owned_network=true")
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertIn(
            "Disposable containers removed.\nnetwork rm owned-network\nDisposable network removed.",
            result.stdout,
        )


class ServiceGateInventoryTests(unittest.TestCase):
    def run_acquisition(self, scenario):
        runner = ACQUISITION.replace('<>"$lane/lease"', '<>/dev/null')
        runner = runner.replace('8<"$lease"', '8</dev/null')
        runner = runner.replace('[[ -f $lease ]]', '[[ $candidate_slot != 4 ]]')
        result = subprocess.run(
            ["bash", "-c", f"inventory_shim={quote(INVENTORY_SHIM)}\n{ACQUISITION_STUB}"
             f"\n{runner}\ntrap - EXIT", "--", scenario],
            stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, timeout=12,
        )
        self.assertEqual(result.returncode, 0, result.stdout)
        return result.stdout

    def assert_acquired_slot(self, output, slot):
        self.assertIn(f"Service gate slot {slot} acquired", output)
        self.assertEqual(
            [line for line in output.splitlines() if line.startswith("bridge allocated")],
            [f"bridge allocated for slot {slot}"],
        )

    def test_replacement_holder_is_inspected_and_blocks_slot(self):
        output = self.run_acquisition("replacement")
        self.assertIn(
            "slot 1 round 1\nslot 1 inspected container ['vanishing']\n"
            "slot 1 round 2\nslot 1 inspected container ['new-holder']\n"
            "slot 1 round 3\nslot 1 inspected container ['new-holder']",
            output,
        )
        self.assert_acquired_slot(output, 2)

    def test_changing_inventory_skips_slot_after_four_rounds(self):
        for scenario in ("networks", "mounts"):
            with self.subTest(scenario=scenario):
                output = self.run_acquisition(scenario)
                self.assertIn("Skipping service gate slot 1: inventory did not stabilize after 4 rounds.", output)
                self.assertEqual(output.count("slot 1 round "), 4)
                self.assert_acquired_slot(output, 2)

    def test_inventory_order_does_not_affect_stability(self):
        output = self.run_acquisition("order")
        self.assertEqual(output.count("slot 1 round "), 2)
        self.assert_acquired_slot(output, 1)

    def test_earlier_stopped_container_is_removed_with_its_anonymous_volumes(self):
        output = self.run_acquisition("stale")
        commands = [line for line in output.splitlines() if "docker container rm" in line]
        self.assertEqual(commands, ["docker container rm --volumes old-stopped"])
        self.assertNotIn("unexpected Docker command", output)
        self.assert_acquired_slot(output, 1)

    def test_startup_cleans_idle_slot_while_preserving_busy_slot(self):
        output = self.run_acquisition("cross-slot")
        commands = [line for line in output.splitlines()
                    if line.startswith(("startup lease", "docker container rm"))]
        self.assertEqual(commands, [
            "startup lease slot 2", "docker container rm --volumes earlier-stopped-slot-2",
            "startup lease slot 3",
        ])
        self.assertNotIn("unexpected Docker command", output)
        self.assert_acquired_slot(output, 1)

    def test_current_run_container_in_slot_blocks_reclamation(self):
        output = self.run_acquisition("current conflict")
        self.assertNotIn("docker container rm", output)
        self.assertNotIn("unexpected Docker command", output)
        self.assert_acquired_slot(output, 2)

    def test_slot_keeps_running_and_recently_stopped_test_containers(self):
        for scenario in ("running test", "young test"):
            with self.subTest(scenario=scenario):
                output = self.run_acquisition(scenario)
                self.assertNotIn("docker container rm", output)
                self.assert_acquired_slot(output, 2)

    def test_unverified_inspection_skips_slot(self):
        for scenario, message in (
            ("inspect failure", "container inspection failed without a listed ID disappearing"),
            ("incomplete", "incomplete container inspection"),
        ):
            with self.subTest(scenario=scenario):
                output = self.run_acquisition(scenario)
                self.assertIn(f"Skipping service gate slot 1: {message}.", output)
                self.assert_acquired_slot(output, 2)


class ServiceGateParallelTests(unittest.TestCase):
    def run_selection(self, scenario, *gates):
        self.assertTrue("\nrun_gate_groups() {" in LOCAL, "missing parallel dispatcher")
        dispatcher = LOCAL[LOCAL.index("\ngate_groups() {"):LOCAL.index('\nif [[ ${1:-} == --help')]
        # Exercise the dispatcher with simulated artifact publication and no
        # filesystem or Docker dependencies.
        dispatcher = dispatcher.replace('[[ ! -f $ready ]]', '[[ $scenario == build-fails || $scenario == cancel ]]')
        stub = r'''
set -euo pipefail
scenario=$1
shift
dispatcher_pid=$$
export scenario dispatcher_pid
mkdir() { :; }
sleep() { command sleep 0.01; }
'''
        worker = r'''
set -euo pipefail
run() {
    local role=$4 run_id=$2 attempt
    shift 4
    local -a selected=()
    while [[ $1 != -- ]]; do selected+=("$1"); shift; done
    shift
    if [[ $role == build ]]; then printf 'compile: %s\n' "$*"; fi
    if [[ $role == test && $scenario == slot-busy && $run_id != *-retry ]]; then
        printf 'busy: %s\n' "${selected[*]}"
        return 75
    fi
    printf '%s: %s\n' "$role" "${selected[*]}"
    if [[ $role == build && $scenario == build-fails ]]; then return 42; fi
    if [[ $role == test && $scenario == test-fails && ${selected[0]} == activity ]]; then return 101; fi
    if [[ $role == build && $scenario == cancel ]]; then
        trap 'echo worker-cancelled; exit 143' TERM
        kill -TERM "$dispatcher_pid"
        for ((attempt=0; attempt<80; attempt++)); do command sleep 0.05; done
    fi
}
run "$@"
'''
        return subprocess.run(
            ["bash", "-c", stub + dispatcher + '\nrun_gate_groups "$@"', "--", scenario,
             "/nonexistent", "fixture", worker, *gates],
            capture_output=True, text=True, timeout=12,
        )

    def test_one_compiling_slot_and_two_portable_groups(self):
        result = self.run_selection("success", "activity", "object_lifecycle", "projects")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertCountEqual(result.stdout.splitlines(), [
            "compile: activity object_lifecycle projects", "build: object_lifecycle", "test: activity", "test: projects",
        ])

    def test_existing_single_slot_path(self):
        result = self.run_selection("success", "activity")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, "single: activity\n")

    def test_single_assembly_target_uses_the_prebuilt_dispatcher(self):
        for gate in ("catalog", "catalog_scoped", "scenarios", "parity_projects", "parity_storage"):
            with self.subTest(gate=gate):
                result = self.run_selection("success", gate)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(result.stdout, f"compile: {gate}\nbuild: {gate}\n")

    def test_capture_gates_can_use_read_only_test_workers(self):
        result = self.run_selection("success", "object_lifecycle", "native_capture", "scenarios")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertCountEqual(result.stdout.splitlines(), [
            "compile: object_lifecycle native_capture scenarios", "build: object_lifecycle",
            "test: native_capture", "test: scenarios",
        ])

    def test_build_failure_starts_no_consumers(self):
        result = self.run_selection("build-fails", "activity", "object_lifecycle", "projects")
        self.assertEqual(result.returncode, 42, result.stderr)
        self.assertEqual(result.stdout, "compile: activity object_lifecycle projects\nbuild: object_lifecycle\n")

    def test_failed_group_does_not_cancel_other_groups(self):
        result = self.run_selection("test-fails", "activity", "object_lifecycle", "projects")
        self.assertEqual(result.returncode, 101, result.stderr)
        self.assertIn("test: projects\n", result.stdout)

    def test_busy_slots_fall_back_to_the_published_build(self):
        result = self.run_selection("slot-busy", "activity", "object_lifecycle", "projects")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertCountEqual(result.stdout.splitlines(), [
            "compile: activity object_lifecycle projects", "build: object_lifecycle",
            "busy: activity", "busy: projects", "test: activity", "test: projects",
        ])

    def test_dispatcher_cancellation_reaches_the_compiling_worker(self):
        result = self.run_selection("cancel", "activity", "object_lifecycle", "projects")
        self.assertEqual(result.returncode, 143, result.stderr)
        self.assertIn("worker-cancelled\n", result.stdout)
        self.assertNotIn("test:", result.stdout)


class ServiceGateWarmSyncTests(unittest.TestCase):
    def test_retires_empty_crate_folders_and_keeps_incoming_folders(self):
        trash_root = Path.home() / ".Trash"
        trash_root.mkdir(exist_ok=True)
        fixture = Path(tempfile.mkdtemp(prefix="checklist-gate-sync-", dir=trash_root))
        lane, work, trash = (fixture / name for name in ("lane", "work", "run-trash"))
        work.mkdir()
        retired = Path("server/crates/retired/src/lib.rs")
        kept = Path("server/crates/kept/Cargo.toml")
        stale = Path("server/crates/stale/src")
        cache = Path("server/target/debug")
        for folder in (retired.parent, stale, cache):
            (lane / folder).mkdir(parents=True)
        (lane / retired).write_text("retired contents\n")
        (lane / "source-files").write_text(f"{retired}\n")
        (fixture / "Cargo.toml").write_text("incoming contents\n")
        source = fixture / "source.tar"
        with tarfile.open(source, "w") as archive:
            archive.add(fixture / "Cargo.toml", arcname=str(kept))
        marker = fixture / ".gate-build-inputs.json"
        marker.write_text("{}")
        with tarfile.open(fixture / "quality.tar", "w") as archive:
            archive.add(marker, arcname=marker.name)

        sync = REMOTE.split('# without deleting them.', 1)[1].split("\nPY\n", 1)[0]
        sync = sync.split("<<'PY'\n", 1)[1]
        result = subprocess.run(
            ["python3", "-B", "-", lane, source, work, trash],
            input=sync, capture_output=True, text=True, timeout=12,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertFalse((lane / retired.parents[1]).exists())
        self.assertFalse((lane / stale.parent).exists())
        self.assertEqual((trash / retired).read_text(), "retired contents\n")
        self.assertTrue((trash / "empty-source-folders" / retired.parent).is_dir())
        self.assertTrue((trash / "empty-source-folders" / stale).is_dir())
        self.assertEqual((lane / kept).read_text(), "incoming contents\n")
        self.assertTrue((lane / cache).is_dir())


class ServiceGateArtifactTests(unittest.TestCase):
    def test_only_s3_backend_builds_the_transfer_edge_binary(self):
        config = REMOTE.split("\nconfigure_gates() {", 1)[1].split("\nconfigure_gates", 1)[0]
        script = (
            "configure_gates() {" + config + '\nrole=single\nconfigure_gates "$@"\n'
            'printf "%s %s %s\\n" "$has_s3" "$has_db" "$has_edge"\n'
        )
        for gate in ("s3_backend", "object_lifecycle", "object_retention", "media_intake"):
            with self.subTest(gate=gate):
                result = subprocess.run(["bash", "-ec", script, "--", gate], capture_output=True,
                                        text=True, timeout=12)
                self.assertEqual(result.returncode, 0, result.stderr)
                expected_edge = "true" if gate == "s3_backend" else "false"
                self.assertEqual(result.stdout, f"true true {expected_edge}\n")

    def stage(self, *names, capture=False, copies=1, stdio=False):
        self.assertTrue("\nstage_gate_artifacts() {" in REMOTE, "missing Cargo artifact staging")
        function = REMOTE[REMOTE.index("\nstage_gate_artifacts() {"):REMOTE.index("\nroot=$1")]
        messages = [
            {
                "reason": "compiler-artifact",
                "target": {"kind": ["test"], "name": name, "src_path": f"/scratch/server/crates/checklist-difftest/tests/{name}.rs"},
                "executable": f"/scratch/server/target/debug/deps/{name}-exact",
            }
            for name in names
        ]
        if capture:
            messages.extend([{
                "reason": "compiler-artifact", "profile": {"test": True},
                "target": {"kind": ["lib"], "name": "checklist_cli_capture"},
                "executable": "/scratch/server/target/debug/deps/checklist_cli_capture-exact",
            }] * copies)
        shim = r'''
import io
from pathlib import Path
import shutil
import sys
from unittest.mock import patch

messages = sys.argv.pop(1)
with patch.object(Path, "open", return_value=io.StringIO(messages)), \
        patch.object(Path, "mkdir"), \
        patch.object(Path, "write_text", autospec=True, side_effect=lambda path, text: print(path, text.strip())), \
        patch.object(shutil, "copy2", side_effect=lambda src, dst: print(src, dst)):
    exec(sys.stdin.read(), {})
'''
        payload = "\n".join(map(json.dumps, messages))
        stub = f"python3() {{ shift; command python3 -B -c {quote(shim)} {quote(payload)} \"$@\"; }}\n"
        helpers = ["checklist-server"]
        if capture:
            helpers.append("native-capture")
        if stdio:
            helpers.append("checklist-stdio-fixture")
        stage = f"stage_gate_artifacts 0 {len(helpers)} {' '.join(helpers)} activity projects"
        return subprocess.run(
            ["bash", "-ec", stub + function + '\nlane=/fixed; shared=/run; work=/leader\n' + stage],
            capture_output=True, text=True, timeout=12,
        )

    def test_only_exact_selected_executables_and_runtime_helper_are_copied(self):
        result = self.stage("projects", "unrelated", "activity")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertCountEqual(result.stdout.splitlines(), [
            "/fixed/server/target/debug/checklist-server /run/artifacts/target/debug/checklist-server",
            "/fixed/server/target/debug/deps/activity-exact /run/artifacts/target/debug/deps/activity-exact",
            "/fixed/server/target/debug/deps/projects-exact /run/artifacts/target/debug/deps/projects-exact",
            "/run/artifacts/tests/activity debug/deps/activity-exact\ttests/activity.rs",
            "/run/artifacts/tests/projects debug/deps/projects-exact\ttests/projects.rs",
        ])

    def test_missing_or_duplicate_executable_prevents_publication(self):
        for names, message in (
            (("activity",), "Missing service gate executables: projects"),
            (("activity", "activity", "projects"), "Duplicate executable for service gate activity"),
        ):
            with self.subTest(names=names):
                result = self.stage(*names)
                self.assertEqual(result.returncode, 1, result.stderr)
                self.assertIn(message, result.stderr)
                self.assertEqual(result.stdout, "")

    def test_client_gate_stages_the_synthetic_stdio_example(self):
        result = self.stage("activity", "projects", stdio=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("/fixed/server/target/debug/examples/checklist-stdio-fixture "
                      "/run/artifacts/target/debug/examples/checklist-stdio-fixture\n", result.stdout)

    def test_capture_fixture_is_staged_with_its_exact_executable_path(self):
        result = self.stage("activity", "projects", capture=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("/run/artifacts/tests/native-capture debug/deps/checklist_cli_capture-exact\n", result.stdout)
        self.assertIn("/fixed/server/target/debug/deps/checklist_cli_capture-exact "
                      "/run/artifacts/target/debug/deps/checklist_cli_capture-exact\n", result.stdout)
        for copies, message in ((0, "Missing"), (2, "Duplicate")):
            with self.subTest(copies=copies):
                result = self.stage("activity", "projects", capture=True, copies=copies)
                self.assertEqual(result.returncode, 1, result.stderr)
                self.assertIn(f"{message} native capture fixture executable", result.stderr)
                self.assertEqual(result.stdout, "")

    def test_capture_builder_compiles_the_library_fixture_without_running_it(self):
        body = REMOTE.split(': > /build-run/cargo-messages.json', 1)[1].split("\n        ' --", 1)[0]
        body = body.replace("/build-run/cargo-messages.json", "/dev/null")
        stub = 'cargo() { printf "%s\\n" "$*" >&2; }; trap() { :; };\n'
        result = subprocess.run(
            ["bash", "-euc", stub + body, "--", "native-capture", "--", "--test", "scenarios"],
            capture_output=True, text=True, timeout=12,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("test --locked -p checklist-cli-capture --lib --no-run --message-format=json", result.stderr)
        self.assertEqual(result.stderr.count("test --locked -p checklist-cli-capture"), 1)
        self.assertNotIn("linux_native_git_fixture", result.stderr)

    def test_capture_runs_the_same_fixture_on_every_worker_role(self):
        block = REMOTE.split('        if [[ -v CHECKLIST_6D_SCRATCH ]]; then', 1)[1].split('        test_threads=', 1)[0]
        block = 'if [[ -v CHECKLIST_6D_SCRATCH ]]; then' + block
        for variable in ("CHECKLIST_6D_SCRATCH", "CHECKLIST_GATE_PREBUILT"):
            block = block.replace(f"[[ -v {variable} ]]", f"[[ -n ${{{variable}+x}} ]]")
        block = block.replace('read -r capture < /gate-tests/native-capture',
                              "read -r capture <<< debug/deps/checklist_cli_capture-exact")
        stub = r'''
CHECKLIST_6D_SCRATCH=/gate-run
cd() { printf 'cwd=%s\n' "$1"; }
rustc() { printf '/rust/lib\n'; }
run_gate_user() { printf 'fixture=%s\n' "$*"; return "${fixture_status:-0}"; }
cargo() { printf 'cargo=%s\n' "$*"; }
'''
        for role in ("single", "build", "test"):
            with self.subTest(role=role):
                prebuilt = "" if role == "single" else "CHECKLIST_GATE_PREBUILT=1\n"
                result = subprocess.run(["bash", "-euc", stub + prebuilt + block],
                                        capture_output=True, text=True, timeout=12)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn("source_capture::snapshot::tests::linux_native_git_fixture", result.stdout)
                if role == "single":
                    self.assertIn("cargo=test --locked -p checklist-cli-capture --lib", result.stdout)
                else:
                    self.assertNotIn("cargo=", result.stdout)
                    self.assertIn("cwd=/scratch/server/crates/checklist-cli-capture", result.stdout)
                    self.assertIn("fixture=/scratch/server/target/debug/deps/checklist_cli_capture-exact", result.stdout)
        result = subprocess.run(["bash", "-euc", stub + "CHECKLIST_GATE_PREBUILT=1\nfixture_status=49\n" + block],
                                capture_output=True, text=True, timeout=12)
        self.assertEqual(result.returncode, 49, result.stderr)

    def test_split_catalog_and_move_verifier_gates_register_their_dependencies(self):
        config = REMOTE.split("\nconfigure_gates() {", 1)[1].split("\nconfigure_gates", 1)[0]
        for gate, flags in (("catalog_scoped", "true true true true false false"),
                            ("move_verify", "true true true false true false"),
                            ("parity_projects", "true true false true false false"),
                            ("native_capture", "true true true false false true"),
                            ("scenarios", "true true true true true true")):
            with self.subTest(gate=gate):
                script = ("configure_gates() {" + config + '\nrole=test\nconfigure_gates "$@"\n'
                          'echo "$has_s3 $has_db $has_client $has_assembly $has_move_import $has_native_capture"\n'
                          'echo "${test_flags[*]}"')
                result = subprocess.run(["bash", "-euc", script, "--", gate],
                                        capture_output=True, text=True, timeout=12)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(result.stdout, f"{flags}\n--test {gate}\n")

    def test_prebuilt_tests_keep_case_filters_and_continue_after_failure(self):
        marker = "cat > \"$shared/artifacts/tests/run\" <<'SCRIPT'\n"
        self.assertTrue(marker in REMOTE, "missing copied binary runner")
        runner = REMOTE.split(marker, 1)[1].split("\nSCRIPT\n", 1)[0]
        runner = runner.replace('< "/gate-tests/$gate"', '< <(manifest "$gate")')
        runner = runner.replace('"$target/$binary" "$@" ||', 'run_case "$target/$binary" "$@" ||')
        stub = r'''
cd() { [[ $1 == /scratch/server/crates/checklist-difftest ]]; }
rustc() { printf '%s\n' /rust/lib; }
manifest() { printf 'debug/deps/%s-exact\ttests/%s.rs\n' "$1" "$1"; }
run_case() {
    printf '%s\n' "$*"
    [[ $1 != */activity-exact ]]
}
'''
        filters = ["--nocapture", "--test-threads=1", "--exact", "module::selected"]
        result = subprocess.run(
            ["bash", "-c", stub + runner, "--", "--test", "activity", "--test", "projects", "--", *filters],
            capture_output=True, text=True, timeout=12,
        )
        self.assertEqual(result.returncode, 101, result.stderr)
        self.assertEqual(result.stdout.splitlines(), [
            " ".join([f"/scratch/server/target/debug/deps/{name}-exact", *filters])
            for name in ("activity", "projects")
        ])
        self.assertIn("    `-p checklist-difftest --test activity`\n", result.stderr)

    def test_only_assembly_binaries_keep_fixture_root(self):
        source = REMOTE.split("\nrun_gate_binary() {", 1)[1].split("\nresolve_parity_cases()", 1)[0]
        harness = r'''
CHECKLIST_GATE_USER=42:43
CHECKLIST_GATE_ASSEMBLIES='catalog_scoped scenarios parity_storage'
setpriv() { printf 'dropped %s\n' "$*"; }
probe() { printf 'direct %s\n' "$*"; }
run_gate_binary scenarios probe exact-scenario
run_gate_binary catalog probe ordinary-catalog
run_gate_binary parity_storage probe exact-parity
run_gate_binary native_capture probe capture
unset CHECKLIST_GATE_USER
run_gate_binary client_protocol probe ordinary
'''
        result = subprocess.run(["bash", "-euc", "run_gate_binary() {" + source + harness],
                                capture_output=True, text=True, timeout=12)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.splitlines(), [
            "direct exact-scenario",
            "dropped --reuid 42 --regid 43 --clear-groups -- probe ordinary-catalog",
            "direct exact-parity",
            "dropped --reuid 42 --regid 43 --clear-groups -- probe capture",
            "direct ordinary",
        ])

    def test_partial_case_output_cannot_interrupt_another_slot_line(self):
        start = REMOTE.index('\nrunner=(timeout -k 5 1050 docker start')
        runner = REMOTE[start:REMOTE.index("\ncargo_started=true", start)]
        stub = r'''
role=test
cargo=fixture
timeout() {
    printf 'test fixture ... '
    command sleep 0.3
    printf 'ok\n'
    return 42
}
export -f timeout
'''
        command = r'''
"${runner[@]}" &
worker=$!
command sleep 0.1
echo 'Disposable containers removed.'
wait "$worker"
'''
        result = subprocess.run(
            ["bash", "-c", stub + runner + command], capture_output=True, text=True, timeout=12,
        )
        self.assertEqual(result.returncode, 42, result.stderr)
        self.assertEqual(result.stdout.splitlines(), ["Disposable containers removed.", "test fixture ... ok"])


if __name__ == "__main__":
    unittest.main()
