from pathlib import Path
from shlex import quote
import json
import os
import stat
import subprocess
import tarfile
import tempfile
import time
import unittest


REMOTE = Path(__file__).with_name("service-gates-remote.sh").read_text()
LOCAL = Path(__file__).with_name("service-gates.sh").read_text()
# Run the real launch, traps and cleanup with no Docker or workspace writes.
LIFECYCLE = REMOTE[REMOTE.index("\nstarted=$SECONDS"):REMOTE.index("\n# Use one subnet")]
ACQUISITION = REMOTE[REMOTE.index("\nstarted=$SECONDS"):REMOTE.index("\n# Preserve unchanged source")]


def retire_sync_fixture(fixture):
    trash = Path.home() / ".Trash"
    trash.mkdir(exist_ok=True)
    fixture.rename(trash / fixture.name)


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


class ServiceGateMoveFixtureTests(unittest.TestCase):
    def test_mixed_scenarios_schedule_s5_separately_from_ordinary_cases(self):
        start = LOCAL.index("split_s5_cases() {")
        end = LOCAL.index("run_gate_groups() {", start)
        harness = r'''
s5_case=s5::s5_move_and_catalog
split_s5=false
CHECKLIST_3I_CASES=$1
split_s5_cases "$2"
printf '%s|%s|%s\n' "$split_s5" "$CHECKLIST_3I_CASES" "${CHECKLIST_GATE_SKIP_S5:-0}"
'''
        for cases, gate, expected in (
            ("", "scenarios", "true||1"),
            ("s5::s5_move_and_catalog,s1::worker", "scenarios", "true|s1::worker|1"),
            ("s5::s5_move_and_catalog", "scenarios", "false|s5::s5_move_and_catalog|0"),
            ("s1::worker", "scenarios", "false|s1::worker|0"),
            ("", "move_verify", "false||0"),
        ):
            with self.subTest(cases=cases, gate=gate):
                result = subprocess.run(["bash", "-euc", LOCAL[start:end] + harness, "--", cases, gate],
                                        capture_output=True, text=True, timeout=12)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(result.stdout.strip(), expected)

    def test_binds_ext4_only_inside_the_scenario_runner(self):
        start = LIFECYCLE.index("\nprepare_s5_scratch() {")
        end = LIFECYCLE.index("\ncontainers_removed() {")
        harness = r'''
set -euo pipefail
work=$1/run
mkdir "$work"
cargo_env=()
cargo_mounts=()
truncate() { [[ $1 == -s && $2 == 2G ]]; touch "$3"; }
timeout() { printf '%s\n' "${*:4}"; }
findmnt() { printf '%s\n' ext4; }
mountpoint() { [[ $* == '-q scratch' ]]; }
prepare_s5_scratch
printf 'bind=%s\nenv=%s\n' "${cargo_mounts[*]}" "${cargo_env[*]}"
timeout() { if [[ $* == *losetup* ]]; then return 0; fi; printf '%s\n' "${*:4}"; }
remove_s5_scratch
'''
        with tempfile.TemporaryDirectory() as folder:
            result = subprocess.run(["bash", "-c", LIFECYCLE[start:end] + harness, "--", folder],
                                    capture_output=True, text=True, timeout=12)
            self.assertEqual(result.returncode, 0, result.stderr)
            protected = f"{folder}/run-s5"
            self.assertIn(f"mount -t ext4 -o loop,nodev,nosuid,noexec {protected}/scratch.ext4", result.stdout)
            self.assertIn(f"src={protected}/scratch/workspace,dst=/srv/appdata/checklist/move/gate", result.stdout)
            self.assertIn(f"mkdir -m 0700 {protected}/scratch/workspace {protected}/scratch/garage", result.stdout)
            self.assertIn("env=-e CHECKLIST_GATE_S5_SCRATCH=/srv/appdata/checklist/move/gate", result.stdout)
            self.assertIn("sudo -n umount scratch", result.stdout)
            self.assertFalse(Path(protected).exists())

    def test_s5_hook_uses_private_socket_and_host_tool_with_exact_slot_identity(self):
        start = LIFECYCLE.index("\nstart_s5_durability() {")
        end = LIFECYCLE.index("\nremove_s5_scratch() (")
        harness = r'''
set -euo pipefail
run=fictional-run-2
lane=/fixture-slot
work=/fixture-slot/runs/$run
slot=2
pg_id=fixture-database
garage_image_id=fixture-image
cargo_env=()
check_host_input() { :; }
timeout() { printf '%s\n' "${*:4}"; }
until_ready() { printf '%s\n' "$*"; }
start_s5_durability
wait "$s5_helper"
printf '%s\n' "${cargo_env[@]}"
'''
        result = subprocess.run(["bash", "-c", LIFECYCLE[start:end] + harness],
                                capture_output=True, text=True, timeout=12)
        self.assertEqual(result.returncode, 0, result.stderr)
        relative = "server/crates/checklist-difftest/fixtures/7Ac/s5_durability.py"
        self.assertIn(f"sudo -n python3 -IB /fixture-slot/{relative} host fictional-run-2 2 "
                      "fixture-database fixture-image", result.stdout)
        self.assertIn("10 test -S /fixture-slot/runs/fictional-run-2/s5-garage.sock", result.stdout)
        assignment, = (line for line in result.stdout.splitlines() if line.startswith("CHECKLIST_7AC_"))
        self.assertEqual(json.loads(assignment.split("=", 1)[1]),
                         ["python3", "-B", f"/scratch/{relative}", "relay",
                          "/scratch/runs/fictional-run-2/s5-garage.sock"])

    def test_admin_is_loopback_with_one_read_only_fixture_token_file(self):
        setup = REMOTE.split("\nprepare_move_admin() {", 1)[1].split("\nif $has_s3; then", 1)[0]
        harness = r'''
set -euo pipefail
umask 077
work=$1
admin_port=20102
garage_mounts=()
cargo_mounts=()
cargo_env=()
prepare_move_admin
printf '%s\n' "${garage_mounts[*]}" "${cargo_mounts[*]}" "${cargo_env[*]}"
'''
        with tempfile.TemporaryDirectory() as folder:
            result = subprocess.run(["bash", "-c", "prepare_move_admin() {" + setup + harness, "--", folder],
                                    capture_output=True, text=True, timeout=12)
            self.assertEqual(result.returncode, 0, result.stderr)
            garage, cargo, environment = result.stdout.splitlines()
            self.assertEqual(garage, cargo)
            self.assertIn(f"src={folder}/garage-admin-token,dst=/run/checklist-gate-garage-admin,readonly", garage)
            self.assertIn("CHECKLIST_MOVE_FIXTURE_GARAGE_ADMIN=http://127.0.0.1:20102", environment)
            self.assertIn("CHECKLIST_MOVE_FIXTURE_GARAGE_ADMIN_TOKEN_FILE=/run/checklist-gate-garage-admin", environment)
            config = (Path(folder) / "garage.toml").read_text()
            self.assertIn('api_bind_addr = "127.0.0.1:20102"', config)
            self.assertIn('admin_token_file = "/run/checklist-gate-garage-admin"', config)
            self.assertEqual((Path(folder) / "garage-admin-token").stat().st_mode & 0o777, 0o600)

    def test_move_sdk_is_bootstrapped_only_when_needed(self):
        start = REMOTE.index("        if [[ -n ${CHECKLIST_MOVE_FIXTURE_GARAGE_ADMIN_TOKEN_FILE:-} ]]")
        end = REMOTE.index("        if [[ -v CHECKLIST_4B_PG_TOOLS ]]", start)
        harness = r'''
present=$1
if [[ $present != ordinary ]]; then
    CHECKLIST_MOVE_FIXTURE_GARAGE_ADMIN_TOKEN_FILE=/fixture-token
fi
python3() { [[ $present == installed ]]; }
timeout() { printf '%s\n' "${*:3}"; }
'''
        for present in ("ordinary", "installed", "missing"):
            with self.subTest(present=present):
                result = subprocess.run(["bash", "-euc", harness + REMOTE[start:end], "--", present],
                                        capture_output=True, text=True, timeout=12)
                self.assertEqual(result.returncode, 0, result.stderr)
                if present == "missing":
                    self.assertEqual(result.stdout.splitlines(), [
                        "90 apt-get -qq update",
                        "90 apt-get -qq install -y --no-install-recommends python3-boto3",
                    ])
                else:
                    self.assertEqual(result.stdout, "")

    def test_exact_s5_starts_without_precreating_its_managed_bucket(self):
        start = REMOTE.index('    buckets=("$(fixture_constant EXPORTS)")')
        end = REMOTE.index("    for bucket", start)
        harness = r'''
s5_case=s5::s5_move_and_catalog
CHECKLIST_3I_CASES=$1
fixture_constant() { printf '%s\n' "$1"; }
'''
        for cases, buckets in (("", ["EXPORTS", "MANAGED"]),
                               ("s5::s5_move_and_catalog", ["EXPORTS"])):
            with self.subTest(cases=cases):
                script = harness + REMOTE[start:end] + 'printf "%s\\n" "${buckets[@]}"'
                result = subprocess.run(["bash", "-euc", script, "--", cases],
                                        capture_output=True, text=True, timeout=12)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(result.stdout.splitlines(), buckets)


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
    if [[ $role == test && $run_id == *-s5* ]]; then
        [[ $CHECKLIST_3I_CASES == s5::s5_move_and_catalog && $CHECKLIST_GATE_SKIP_S5 == 0 ]]
        printf 'isolated: %s\n' "${selected[*]}"
    else
        printf '%s: %s\n' "$role" "${selected[*]}"
    fi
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

    def test_single_target_with_root_setup_uses_the_prebuilt_dispatcher(self):
        for gate in ("catalog", "catalog_scoped", "scenarios", "parity_projects", "parity_storage", "move_verify"):
            with self.subTest(gate=gate):
                result = self.run_selection("success", gate)
                self.assertEqual(result.returncode, 0, result.stderr)
                isolated = "isolated: scenarios\n" if gate == "scenarios" else ""
                self.assertEqual(result.stdout, f"compile: {gate}\nbuild: {gate}\n{isolated}")

    def test_capture_gates_can_use_read_only_test_workers(self):
        result = self.run_selection("success", "object_lifecycle", "native_capture", "scenarios")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertCountEqual(result.stdout.splitlines(), [
            "compile: object_lifecycle native_capture scenarios", "build: object_lifecycle",
            "test: native_capture", "test: scenarios", "isolated: scenarios",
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
    def assert_shared_file_replaced(self, incoming, mode):
        fixture = Path(tempfile.mkdtemp(prefix="checklist-gate-sync-")).resolve()
        self.addCleanup(retire_sync_fixture, fixture)
        lane, work, trash = (fixture / name for name in ("lane", "work", "run-trash"))
        work.mkdir()
        relative = Path("server/input.txt")
        destination = lane / relative
        destination.parent.mkdir(parents=True)
        outside = fixture / "outside.txt"
        outside.write_bytes(b"original")
        outside.chmod(0o600)
        destination.hardlink_to(outside)
        source_file = fixture / "input.txt"
        source_file.write_bytes(incoming)
        source_file.chmod(mode)
        source = fixture / "source.tar"
        with tarfile.open(source, "w") as archive:
            archive.add(source_file, arcname=str(relative))
        marker = fixture / ".gate-build-inputs.json"
        marker.write_text("{}")
        with tarfile.open(fixture / "quality.tar", "w") as archive:
            archive.add(marker, arcname=marker.name)

        self.run_sync(lane, source, work, trash)

        self.assertEqual(outside.read_bytes(), b"original")
        self.assertEqual(stat.S_IMODE(outside.stat().st_mode), 0o600)
        self.assertFalse(destination.samefile(outside))
        self.assertEqual(destination.read_bytes(), incoming)
        self.assertEqual(stat.S_IMODE(destination.stat().st_mode), mode)

    def test_compare_replaces_shared_file(self):
        self.assert_shared_file_replaced(b"original", 0o600)

    def test_write_replaces_shared_file(self):
        self.assert_shared_file_replaced(b"updated", 0o600)

    def test_permissions_replace_shared_file(self):
        self.assert_shared_file_replaced(b"original", 0o640)

    def test_retires_empty_crate_folders_and_keeps_incoming_folders(self):
        fixture = Path(tempfile.mkdtemp(prefix="checklist-gate-sync-")).resolve()
        self.addCleanup(retire_sync_fixture, fixture)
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

        self.run_sync(lane, source, work, trash)
        self.assertFalse((lane / retired.parents[1]).exists())
        self.assertFalse((lane / stale.parent).exists())
        self.assertEqual((trash / retired).read_text(), "retired contents\n")
        self.assertTrue((trash / "empty-source-folders" / retired.parent).is_dir())
        self.assertTrue((trash / "empty-source-folders" / stale).is_dir())
        self.assertEqual((lane / kept).read_text(), "incoming contents\n")
        self.assertTrue((lane / cache).is_dir())

    def run_sync(self, lane, source, work, trash):
        sync = REMOTE.split('# without deleting them.', 1)[1].split("\nPY\n", 1)[0]
        sync = sync.split("<<'PY'\n", 1)[1]
        result = subprocess.run(
            ["python3", "-B", "-", lane, source, work, trash],
            input=sync, capture_output=True, text=True, timeout=12,
        )
        self.assertEqual(result.returncode, 0, result.stderr)


class ServiceGateArtifactTests(unittest.TestCase):
    def test_only_s3_backend_builds_the_transfer_edge_binary(self):
        config = REMOTE.split("\nconfigure_gates() {", 1)[1].split("\nconfigure_gates", 1)[0]
        script = (
            "configure_gates() {" + config + '\nrole=single\nconfigure_gates "$@"\n'
            'printf "%s %s %s\\n" "$has_s3" "$has_db" "$has_edge"\n'
        )
        for gate in ("s3_backend", "object_lifecycle", "object_retention", "media_intake", "incremental_backups"):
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
        for gate, cases, flags in (
            ("catalog_scoped", "", "true true true true false false false false"),
            ("move_import", "", "true true true false true false false false"),
            ("move_verify", "", "true true true false true false true false"),
            ("parity_projects", "", "true true false true false false false false"),
            ("native_capture", "", "true true true false false true false false"),
            ("scenarios", "", "true true true true true true true true"),
            ("scenarios", "s1::s1_agent_work_cycle", "true true true true true true false false"),
            ("scenarios", "s5::s5_move_and_catalog", "true true true true true true true true"),
        ):
            with self.subTest(gate=gate, cases=cases):
                script = ("configure_gates() {" + config + f'\nCHECKLIST_3I_CASES={quote(cases)}\n'
                          'role=test\nconfigure_gates "$@"\n'
                          'echo "$has_s3 $has_db $has_client $has_assembly $has_move_import $has_native_capture '
                          '$has_move_admin $has_s5"\n'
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
CHECKLIST_GATE_S5_SCRATCH=/srv/appdata/checklist/move/gate
CHECKLIST_3I_SCRATCH=/gate-run
setpriv() { printf 'dropped %s\n' "$*"; }
probe() { printf 'direct %s %s\n' "$CHECKLIST_3I_SCRATCH" "$*"; }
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
            "direct /srv/appdata/checklist/move/gate exact-scenario",
            "dropped --reuid 42 --regid 43 --clear-groups -- probe ordinary-catalog",
            "direct /gate-run exact-parity",
            "dropped --reuid 42 --regid 43 --clear-groups -- probe capture",
            "direct /gate-run ordinary",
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


TRIM = REMOTE.split('"$root/.Trash/$run/stale-cargo-output"', 1)[1]
TRIM = TRIM.split("<<'PY' ||\n", 1)[1].split("\nPY\n", 1)[0]
HOUR = 3600
STALE_HASH, FRESH_HASH, NESTED_HASH = "a" * 16, "b" * 16, "c" * 16


class ServiceGateTargetTrimTests(unittest.TestCase):
    def setUp(self):
        fixture = Path(tempfile.mkdtemp(prefix="checklist-gate-trim-")).resolve()
        self.addCleanup(retire_sync_fixture, fixture)
        self.target, self.trash = fixture / "target", fixture / "run-trash"
        self.now = time.time()

    def put(self, relative, age_hours, content=b"x"):
        path = self.target / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(content)
        self.age(path, age_hours)
        return path

    def age(self, path, age_hours):
        moment = self.now - age_hours * HOUR
        os.utime(path, (moment, moment))

    def age_folders(self, age_hours):
        for folder in sorted((p for p in self.target.rglob("*") if p.is_dir()), reverse=True):
            self.age(folder, age_hours)

    def trim(self, cap_gb="0", keep_hours="48", every_hours="6"):
        result = subprocess.run(
            ["python3", "-", str(self.target), str(self.trash), cap_gb, keep_hours, every_hours],
            input=TRIM, capture_output=True, text=True, timeout=30,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        return result.stdout

    def build_lane(self, fresh_hours=0, stale_hours=100):
        # One current unit whose .d file nobody reads, one obsolete unit, an
        # obsolete incremental cache, a nested profile and unhashed files.
        self.put(f"debug/deps/libcore_crate-{FRESH_HASH}.rlib", fresh_hours)
        self.put(f"debug/deps/core_crate-{FRESH_HASH}.d", stale_hours)
        self.put(f"debug/.fingerprint/core_crate-{FRESH_HASH}/lib-core_crate", fresh_hours)
        self.put(f"debug/deps/libold_crate-{STALE_HASH}.rlib", stale_hours)
        self.put(f"debug/.fingerprint/old_crate-{STALE_HASH}/lib-old_crate", stale_hours)
        self.put(f"debug/build/old_crate-{STALE_HASH}/out/generated.rs", stale_hours)
        self.put("debug/incremental/old_crate-1x2y3z/s-old/query-cache.bin", stale_hours)
        self.put("debug/incremental/core_crate-4u5v6w/s-new/query-cache.bin", fresh_hours)
        self.put(f"x86_64-unknown-linux-musl/release/deps/libnested-{NESTED_HASH}.rlib", stale_hours)
        self.put(f"x86_64-unknown-linux-musl/release/.fingerprint/nested-{NESTED_HASH}/lib-nested", stale_hours)
        self.put("debug/checklist", stale_hours)
        self.age_folders(stale_hours)

    def test_moves_whole_stale_units_and_keeps_current_ones(self):
        self.build_lane()
        output = self.trim()
        self.assertIn("moved 3 stale units", output)
        for kept in (f"debug/deps/core_crate-{FRESH_HASH}.d", f"debug/deps/libcore_crate-{FRESH_HASH}.rlib",
                     f"debug/.fingerprint/core_crate-{FRESH_HASH}/lib-core_crate",
                     "debug/incremental/core_crate-4u5v6w/s-new/query-cache.bin", "debug/checklist"):
            self.assertTrue((self.target / kept).is_file(), kept)
        for moved in (f"debug/deps/libold_crate-{STALE_HASH}.rlib",
                      f"debug/.fingerprint/old_crate-{STALE_HASH}/lib-old_crate",
                      f"debug/build/old_crate-{STALE_HASH}/out/generated.rs",
                      "debug/incremental/old_crate-1x2y3z/s-old/query-cache.bin",
                      f"x86_64-unknown-linux-musl/release/deps/libnested-{NESTED_HASH}.rlib",
                      f"x86_64-unknown-linux-musl/release/.fingerprint/nested-{NESTED_HASH}/lib-nested"):
            self.assertFalse((self.target / moved).exists(), moved)
            self.assertTrue((self.trash / moved).is_file(), moved)
        self.assertTrue((self.target / ".gate-trim-stamp").is_file())

    def test_counts_back_from_the_newest_read_in_an_idle_lane(self):
        self.build_lane(fresh_hours=200, stale_hours=300)
        self.assertIn("moved 3 stale units", self.trim())
        self.assertTrue((self.target / f"debug/deps/libcore_crate-{FRESH_HASH}.rlib").is_file())

    def test_a_listed_folder_does_not_keep_its_unit(self):
        self.build_lane()
        self.age(self.target / f"debug/build/old_crate-{STALE_HASH}/out", 100)
        stale_folder = self.target / f"debug/build/old_crate-{STALE_HASH}"
        info = stale_folder.stat()
        os.utime(stale_folder, (self.now, info.st_mtime))
        self.assertIn("moved 3 stale units", self.trim())

    def test_under_the_cap_moves_nothing(self):
        self.build_lane()
        self.assertIn("moved 0 stale units", self.trim(cap_gb="1"))
        self.assertFalse(self.trash.exists())

    def test_recent_stamp_skips_the_scan(self):
        self.build_lane()
        (self.target / ".gate-trim-stamp").touch()
        self.assertEqual(self.trim(), "")
        self.assertTrue((self.target / f"debug/deps/libold_crate-{STALE_HASH}.rlib").is_file())

    def test_missing_target_is_a_no_op(self):
        self.assertEqual(self.trim(), "")

    def test_warns_when_no_cargo_profile_is_found(self):
        self.put("unknown-layout/file", 100)
        self.assertIn("warning: no Cargo profile folder", self.trim())

    def test_old_stamp_starts_a_new_scan(self):
        self.build_lane()
        self.age(self.put(".gate-trim-stamp", 7, b""), 7)
        self.assertIn("moved 3 stale units", self.trim())

    def test_default_window_boundary(self):
        self.put(f"debug/deps/libnewest-{FRESH_HASH}.rlib", 0)
        self.put(f"debug/deps/libinside-{STALE_HASH}.rlib", 35)
        self.put(f"debug/deps/liboutside-{NESTED_HASH}.rlib", 37)
        self.put(f"debug/.fingerprint/newest-{FRESH_HASH}/lib-newest", 0)
        self.age_folders(100)
        self.assertIn("moved 1 stale units", self.trim(keep_hours="36"))
        self.assertTrue((self.target / f"debug/deps/libinside-{STALE_HASH}.rlib").is_file())
        self.assertTrue((self.trash / f"debug/deps/liboutside-{NESTED_HASH}.rlib").is_file())

    def test_window_never_drops_below_relatime_margin(self):
        self.put(f"debug/deps/libnewest-{FRESH_HASH}.rlib", 0)
        self.put(f"debug/deps/libread_yesterday-{STALE_HASH}.rlib", 23)
        self.put(f"debug/.fingerprint/newest-{FRESH_HASH}/lib-newest", 0)
        self.age_folders(100)
        self.assertIn("moved 0 stale units", self.trim(keep_hours="1"))

    def test_future_time_does_not_age_the_working_set(self):
        self.build_lane()
        self.put("debug/build/unpacked-" + "d" * 16 + "/out/archive.txt", -100)
        self.assertIn("moved 3 stale units", self.trim())
        self.assertTrue((self.target / f"debug/deps/libcore_crate-{FRESH_HASH}.rlib").is_file())

    def test_used_build_script_run_keeps_its_out_dir(self):
        # A no-op build reads the run unit's fingerprint but not its OUT_DIR files.
        self.build_lane()
        self.put(f"debug/build/core_crate-{FRESH_HASH}/out/generated.rs", 100)
        self.age_folders(100)
        self.trim()
        self.assertTrue((self.target / f"debug/build/core_crate-{FRESH_HASH}/out/generated.rs").is_file())

    def test_failed_move_takes_the_fingerprint_first_and_goes_on(self):
        self.build_lane()
        blocker = self.trash / f"debug/build/old_crate-{STALE_HASH}/blocker"
        blocker.parent.mkdir(parents=True)
        blocker.write_text("")
        output = self.trim()
        self.assertIn("moved 2 stale units", output)
        self.assertIn("1 units not moved", output)
        self.assertFalse((self.target / f"debug/.fingerprint/old_crate-{STALE_HASH}").exists())
        self.assertTrue((self.target / f"debug/build/old_crate-{STALE_HASH}/out/generated.rs").is_file())

    def test_python_failure_does_not_fail_the_gate_run(self):
        ending = "could not trim its build folder; continuing.\" >&2\n"
        start = REMOTE.rindex('python3 - "$lane/server/target"', 0, REMOTE.index("stale-cargo-output"))
        end = REMOTE.index(ending) + len(ending)
        lane = self.target.parent / "lane"
        script = ("set -euo pipefail\ntrap 'exit 9' ERR\n"
                  f"lane={quote(str(lane))} root={quote(str(self.trash))} run=r slot=1\n"
                  "CHECKLIST_SERVICE_GATE_TARGET_CAP_GB=not-a-number\n"
                  + REMOTE[start:end] + "echo after\n")
        self.build_lane()
        (lane / "server").mkdir(parents=True)
        self.target.rename(lane / "server" / "target")
        result = subprocess.run(["bash", "-c", script], capture_output=True, text=True, timeout=30)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.splitlines()[-1], "after")
        self.assertIn("could not trim its build folder", result.stderr)


if __name__ == "__main__":
    unittest.main()
