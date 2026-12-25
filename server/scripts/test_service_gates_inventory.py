"""Test the service gate slot lease and cleanup against a simulated Docker inventory."""

from pathlib import Path
from shlex import quote
import subprocess
import unittest

REMOTE = Path(__file__).with_name("service-gates-remote.sh").read_text()
ACQUISITION = REMOTE[REMOTE.index("\nstarted=$SECONDS"):REMOTE.index("\n# Preserve unchanged source")]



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
    if [[ $* == '-n -E 75 8' ]]; then
        printf 'startup lease slot %s\n' "$candidate_slot" >&3
        if [[ $candidate_slot == 3 ]]; then return 75; fi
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
    if [[ $scenario == inventory-failed ]]; then return 1; fi
    [[ $scenario == cross-slot || $scenario == removal-failed ]] || return 0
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
            if [[ $scenario == removal-failed ]]; then return 1; fi
            printf 'docker container rm --volumes earlier-stopped-slot-2\n' >&3 ;;
        *) printf 'unexpected Docker command: %s\n' "$*" >&3; return 99 ;;
    esac
}
exec 3>&2
"""


class ServiceGateInventoryTests(unittest.TestCase):
    def run_acquisition(self, scenario):
        runner = ACQUISITION.replace('<>"$lane/lease"', '<>/dev/null')
        runner = runner.replace('8<"$lease"', '8</dev/null')
        # test_service_gates_slow_cleanup.py covers the lock and the cleanup of ended runs.
        runner = runner.replace('\n    hold_worker_lock ||', '\n    true ||').replace('\n    finish_left_cleanups\n', '\n')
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

    def test_stopped_container_cleanup_failures_are_visible(self):
        for scenario, message in [
            ("inventory-failed", "Could not inventory stopped test containers"),
            ("removal-failed", "Could not retire stopped test container"),
        ]:
            with self.subTest(scenario=scenario):
                output = self.run_acquisition(scenario)
                self.assertIn(message, output)
                self.assertNotIn("Could not check stopped test containers in slot 3", output)
                self.assert_acquired_slot(output, 1)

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


if __name__ == "__main__":
    unittest.main()
