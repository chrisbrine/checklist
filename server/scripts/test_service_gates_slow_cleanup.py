#!/usr/bin/env python3
"""The launcher's cleanup with a Docker that answers late or never (CL-887).

The stand-in for Docker keeps its own clock: `sleep` moves it, so a wait of a minute takes no time here.
"""

import json
from pathlib import Path
from shlex import quote
import subprocess
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
import service_gates_plan as plan
from service_gates_trash import make_fixture_dir
from test_service_gates import LIFECYCLE, LOCAL, REMOTE

ACQUISITION = REMOTE[REMOTE.index("\nstarted=$SECONDS"):REMOTE.index("\n# Preserve unchanged source")]

RUN = "11111111-1111-4111-8111-111111111111-2"
NAME = f"checklist-gates-{RUN}"
NEVER = 100_000
# Docker's first answer to a stop starts the clock of both removals.
SLOW_DOCKER = r"""
set -euo pipefail
root=$1 run=$2 containers_gone=$3 network_gone=$4
name=checklist-gates-$run network=$name-net shared=$root/runs/parent work=$root/runs/$run
slot=2 role=test gates=(media_decisions) lane=$root
asked=$root/asked
sleep() { SECONDS=$((SECONDS + ${1%.*})); }
is_there() {
    if [[ ! -f $root/has-docker ]]; then return 1; fi
    if [[ ! -f $asked ]]; then return 0; fi
    (( SECONDS - $(cat "$asked") < $1 ))
}
timeout() {
    while [[ $1 != docker ]]; do shift; done
    shift
    case "$1 $2" in
        'ps -aq') if is_there "$containers_gone"; then echo owned-id; fi ;;
        'ps -a') if is_there "$containers_gone"; then echo "$name-pg"; fi ;;
        'network ls')
            if ! is_there "$network_gone"; then return 0; fi
            if [[ $3 == -q ]]; then echo owned-network; else echo "$network"; fi ;;
        'stop -t') [[ -f $asked ]] || echo "$SECONDS" > "$asked" ;;
        'container rm'|'network rm') return 1 ;;
        'compose -p') [[ ! -f $root/has-volumes ]] ;;
        *) echo "unexpected Docker command: $*" >&2; return 99 ;;
    esac
}
"""


class SlowCleanupTests(unittest.TestCase):
    def setUp(self):
        self.root = make_fixture_dir(self, "gate-slow-")
        self.work, self.trash = self.root / "runs" / RUN, self.root / ".Trash" / RUN
        self.data = self.root / "bulk/runs" / RUN / "pgdata"
        for folder in (self.work / "pg19", self.trash, self.root / "runs/parent", self.data):
            folder.mkdir(parents=True)
        (self.data / "rows").write_text("rows")
        (self.work / "batches-done").write_text("media_decisions\n")
        self.report = self.root / "runs/parent/group-reports" / f"{RUN}.json"

    def shell(self, command, *, containers=0, network=0, docker=True):
        if docker:
            (self.root / "has-docker").touch()
        elif (self.root / "has-docker").exists():
            (self.root / "has-docker").rename(self.root / "no-docker")
        return subprocess.run(
            ["bash", "-c", f"{SLOW_DOCKER}\n{LIFECYCLE}\n{command}", "--", str(self.root), RUN, str(containers), str(network)],
            stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, timeout=30, check=False,
        )

    def worker(self, exit_code, **times):
        """A worker that ran its tests, with PostgreSQL data and tools to clean up."""
        return self.shell(
            f"hold_worker_lock\npgdata={quote(str(self.data))} pgdata_bulk={quote(str(self.root / 'bulk'))} pg_tools=$work/pg19\n"
            f"report_postgres_memory() {{ :; }}\nprintf '%s\\n' \"$pgdata\" >&7\ntest_started=$SECONDS\nexit {exit_code}", **times)

    def assert_kept(self, result):
        self.assertTrue((self.data / "rows").is_file() and (self.work / "worker.lock").is_file(), result.stdout)
        for left in (f"container {NAME}-pg", f"network {NAME}-net", f"data {self.data}", f"data {self.work / 'pg19'}"):
            self.assertIn(f"  - {left}\n", result.stdout)

    def assert_clean(self, result):
        self.assertFalse(self.data.exists() or (self.work / "worker.lock").exists(), result.stdout)
        self.assertEqual((self.root / "bulk/.Trash" / RUN / "pgdata/rows").read_text(), "rows")
        self.assertTrue((self.trash / "pg19").is_dir() and (self.trash / "batches-done").is_file())

    def test_a_slow_docker_is_no_failure(self):
        for name, times in (("containers", {"containers": 29}), ("network", {"network": 45}), ("both", {"containers": 55, "network": 100})):
            with self.subTest(slow=name):
                self.setUp()
                result = self.worker(0, **times)
                self.assertEqual(result.returncode, 0, result.stdout)
                self.assertIn(f"Result of {NAME}: tests ok, cleanup ok (", result.stdout)
                self.assert_clean(result)
                report = json.loads(self.report.read_text())
                self.assertEqual((report["status"], report["cleanup"], report["cleanup_issues"]), (0, "ok", []))
                self.assertLessEqual(report["cleanup_s"], max(times.values()) + 3, "it goes on as soon as they are gone")

    def test_a_cleanup_that_fails_never_ends_with_0_and_names_what_stays(self):
        for name, times in (("containers", {"containers": NEVER, "network": NEVER}),):
            with self.subTest(stays=name):
                result = self.worker(0, **times)
                self.assertEqual(result.returncode, 1, result.stdout)
                self.assertIn(f"Result of {NAME}: tests ok, cleanup NOT CONFIRMED (6", result.stdout)
                self.assert_kept(result)

    def test_a_network_that_stays_is_named_too(self):
        result = self.worker(0, network=NEVER)
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn(f"  - network {NAME}-net\n", result.stdout)
        self.assertFalse(self.data.exists(), "its containers are gone, so the data goes")

    def test_volumes_that_stay_are_named_and_tried_again(self):
        stay = self.root / "has-volumes"
        stay.touch()
        result = self.worker(0)
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn(f"  - volumes of {NAME}\n", result.stdout)
        later = "run=22222222-2222-4222-8222-222222222222-1\nfinish_left_cleanups\ntrap - EXIT"
        self.assertIn("Could not finish the cleanup", self.shell(later).stdout)
        stay.rename(self.root / "no-volumes")
        self.assertIn(f"Finished the cleanup of the ended gate run {RUN}.", self.shell(later).stdout)

    def test_a_failed_test_keeps_its_exit_code(self):
        for containers in (0, 29, NEVER):
            for code, expected in ((101, 101), (1, 1), (124, 124), (75, 1)):
                with self.subTest(containers=containers, code=code):
                    self.setUp()
                    result = self.worker(code, containers=containers)
                    self.assertEqual(result.returncode, expected, result.stdout)
                    self.assertIn(f"tests ended with exit {expected}, cleanup ", result.stdout)

    def test_a_later_run_finishes_what_an_ended_one_left(self):
        self.assertEqual(self.worker(0, containers=NEVER, network=NEVER).returncode, 1)
        later = "run=22222222-2222-4222-8222-222222222222-1\nfinish_left_cleanups\ntrap - EXIT"
        still = self.shell(later, containers=NEVER, network=NEVER)
        self.assertEqual(still.returncode, 0, still.stdout)
        self.assertIn(f"Could not finish the cleanup of the ended gate run {RUN}.", still.stdout)
        self.assertTrue((self.data / "rows").is_file())
        result = self.shell(later, docker=False)
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertIn(f"Finished the cleanup of the ended gate run {RUN}.", result.stdout)
        self.assert_clean(result)

    def test_a_later_run_leaves_a_living_worker_alone(self):
        (self.root / "has-docker").touch()
        lock = self.work / "worker.lock"
        lock.write_text(f"{self.data}\n")
        with lock.open() as held:
            subprocess.run(["flock", "-n", str(held.fileno())], pass_fds=(held.fileno(),), check=True)
            result = self.shell("run=22222222-2222-4222-8222-222222222222-1\nfinish_left_cleanups\ntrap - EXIT", docker=False)
        self.assertEqual((result.returncode, result.stdout), (0, ""))
        self.assertTrue((self.data / "rows").is_file() and lock.is_file())

    def seed_leftover(self, run_id):
        work = self.root / "runs" / run_id
        data = self.root / "bulk/runs" / run_id / "pgdata"
        (work / "pg19").mkdir(parents=True)
        data.mkdir(parents=True)
        (data / "rows").write_text("rows")
        lock = work / "worker.lock"
        lock.write_text(f"{data}\n")
        return work, data, lock

    def test_a_noted_path_outside_the_run_is_never_moved(self):
        (self.root / "has-docker").touch()
        other = self.root / "bulk/runs/33333333-3333-4333-8333-333333333333-1/pgdata"
        other.mkdir(parents=True)
        (self.work / "worker.lock").write_text(f"{other}\n")
        result = self.shell("run=22222222-2222-4222-8222-222222222222-1\nfinish_left_cleanups\ntrap - EXIT", docker=False)
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertTrue(other.is_dir() and self.data.is_dir(), result.stdout)

    def test_a_stuck_leftover_run_does_not_starve_later_runs(self):
        stuck = "00000000-0000-4000-8000-000000000000-1"
        clean = "ffffffff-ffff-4fff-8fff-ffffffffffff-1"
        _, stuck_data, stuck_lock = self.seed_leftover(stuck)
        _, clean_data, clean_lock = self.seed_leftover(clean)
        script = (
            f'timeout() {{ while [[ $1 != docker ]]; do shift; done; shift; '
            f'case "$1 $2" in "ps -aq") if [[ $* == *checklist-gates-{stuck}* ]]; then echo stuck-id; fi ;; '
            f'"stop -t"|"container rm"|"network ls"|"compose -p") return 0 ;; esac; }}\n'
            "run=22222222-2222-4222-8222-222222222222-1\nfinish_left_cleanups\ntrap - EXIT"
        )
        result = self.shell(script)
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertIn(f"Could not finish the cleanup of the ended gate run {stuck}.", result.stdout)
        self.assertIn(f"Finished the cleanup of the ended gate run {clean}.", result.stdout)
        self.assertTrue((stuck_data / "rows").is_file() and stuck_lock.is_file(), result.stdout)
        self.assertFalse(clean_data.exists() or clean_lock.exists(), result.stdout)
        self.assertEqual((self.root / "bulk/.Trash" / clean / "pgdata/rows").read_text(), "rows")
        self.assertTrue((self.root / ".Trash" / clean / "worker.lock").is_file())

    def test_leftover_cleanup_scan_stops_at_wall_time_budget(self):
        ids = [f"00000000-0000-4000-8000-00000000000{i}-1" for i in range(1, 6)]
        for run_id in ids:
            self.seed_leftover(run_id)
        clock = self.root / "clock"
        clock.write_text("0\n")
        script = (
            f'sleep() {{ local t; read -r t < {quote(str(clock))}; t=$((t + ${{1%.*}})); '
            f'printf "%s\\n" "$t" > {quote(str(clock))}; SECONDS=$t; }}\n'
            f'set -T\ntrap \'read -r SECONDS < {quote(str(clock))}\' DEBUG\n'
            'timeout() { while [[ $1 != docker ]]; do shift; done; shift; '
            'if [[ $1 == ps && $2 == -aq ]]; then echo stuck-id; fi; }\n'
            "run=22222222-2222-4222-8222-222222222222-1\nfinish_left_cleanups\ntrap - EXIT"
        )
        result = self.shell(script)
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertEqual(result.stdout.count("Could not finish the cleanup of the ended gate run "), 4, result.stdout)
        self.assertIn("Stopped leftover cleanup scan after 60s", result.stdout)

    def test_vanished_or_retired_lock_is_skipped_without_blocking_later_runs(self):
        vanishing = "00000000-0000-4000-8000-000000000000-1"
        later_run = "ffffffff-ffff-4fff-8fff-ffffffffffff-1"
        for mode in ("before-open", "after-open"):
            with self.subTest(mode=mode):
                self.setUp()
                _, v_data, v_lock = self.seed_leftover(vanishing)
                _, l_data, l_lock = self.seed_leftover(later_run)
                (self.root / ".Trash" / vanishing).mkdir(parents=True)
                dest = self.root / ".Trash" / vanishing / "worker.lock"
                if mode == "before-open":
                    hook = (
                        f'set -T\ntrap \'if [[ ${{lock:-}} == {quote(str(v_lock))} && -f $lock '
                        f'&& $BASH_COMMAND == "status=0" ]]; then '
                        f'mv -T -- "$lock" {quote(str(dest))}; fi\' DEBUG\n'
                    )
                else:
                    hook = (
                        f'flock() {{ if [[ ${{other:-}} == {vanishing} && -f {quote(str(v_lock))} ]]; then '
                        f'mv -T -- {quote(str(v_lock))} {quote(str(dest))}; fi; command flock "$@"; }}\n'
                    )
                script = f"{hook}run=22222222-2222-4222-8222-222222222222-1\nfinish_left_cleanups\ntrap - EXIT"
                result = self.shell(script, docker=False)
                self.assertEqual(result.returncode, 0, result.stdout)
                self.assertNotIn("Could not finish the cleanup", result.stdout)
                self.assertNotIn("No such file or directory", result.stdout)
                self.assertNotIn(f"Finished the cleanup of the ended gate run {vanishing}", result.stdout)
                self.assertIn(f"Finished the cleanup of the ended gate run {later_run}.", result.stdout)
                self.assertTrue((v_data / "rows").is_file(), result.stdout)
                self.assertFalse(l_data.exists() or l_lock.exists(), result.stdout)

    def test_early_exit_retires_worker_lock_before_source_sync(self):
        early_run = "44444444-4444-4444-8444-444444444444-1"
        early_work = self.root / "runs" / early_run
        early_work.mkdir(parents=True)
        cmd = f"run={early_run} work={quote(str(early_work))} name=checklist-gates-{early_run}\nhold_worker_lock\nexit 143"
        result = self.shell(cmd, docker=False)
        self.assertEqual(result.returncode, 143, result.stdout)
        self.assertNotIn("Could not retire the lock", result.stdout)
        self.assertFalse((early_work / "worker.lock").exists(), result.stdout)
        self.assertTrue((self.root / ".Trash" / early_run / "worker.lock").is_file(), result.stdout)

    def test_busy_slot_exit_75_retires_unused_worker_lock(self):
        busy_run = "55555555-5555-4555-8555-555555555555-2"
        busy_work = self.root / "runs" / busy_run
        busy_work.mkdir(parents=True)
        lease = self.root / "lease"
        lease.touch()
        stub = (
            f"set -euo pipefail\nroot={quote(str(self.root))} run={busy_run} shared={quote(str(self.root / 'runs/parent'))}\n"
            f"work={quote(str(busy_work))} role=test slots=1 lease_wait=0 slot=0\n"
            f"name=checklist-gates-{busy_run} network=$name-net\n"
            "retire_stopped_containers() { :; }\nfinish_left_cleanups() { :; }\n"
        )
        with lease.open() as held:
            subprocess.run(["flock", "-n", str(held.fileno())], pass_fds=(held.fileno(),), check=True)
            result = subprocess.run(
                ["bash", "-c", f"{stub}{ACQUISITION}"],
                stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, timeout=15, check=False,
            )
        self.assertEqual(result.returncode, 75, result.stdout)
        self.assertFalse((busy_work / "worker.lock").exists(), result.stdout)
        self.assertTrue((self.root / ".Trash" / busy_run / "worker.lock").is_file(), result.stdout)

    def test_traversal_and_symlink_pgdata_paths_are_never_moved(self):
        for case in ("dotdot", "symlink-leaf", "symlink-ancestor"):
            with self.subTest(case=case):
                self.setUp()
                victim = self.root / "victim/runs" / RUN / "pgdata"
                victim.mkdir(parents=True)
                (victim / "keep").write_text("keep")
                if case == "dotdot":
                    noted = f"{self.root}/bulk/../victim/runs/{RUN}/pgdata"
                elif case == "symlink-leaf":
                    link = self.root / "bulk2/runs" / RUN / "pgdata"
                    link.parent.mkdir(parents=True)
                    link.symlink_to(victim)
                    noted = str(link)
                else:
                    alias = self.root / "alias"
                    alias.symlink_to(self.root / "victim")
                    noted = f"{alias}/runs/{RUN}/pgdata"
                (self.work / "worker.lock").write_text(f"{noted}\n")
                result = self.shell("run=22222222-2222-4222-8222-222222222222-1\nfinish_left_cleanups\ntrap - EXIT", docker=False)
                self.assertEqual(result.returncode, 0, result.stdout)
                self.assertTrue((victim / "keep").is_file(), result.stdout)
                if case == "symlink-leaf":
                    self.assertTrue(link.is_symlink(), result.stdout)

    def test_left_s5_scratch_is_named_and_audit_does_not_promise_retry(self):
        with self.subTest(case="s5-scratch"):
            s5_dir = self.root / "runs" / f"{RUN}-s5"
            s5_dir.mkdir()
            result = self.worker(0, containers=NEVER, network=NEVER)
            self.assertEqual(result.returncode, 1, result.stdout)
            self.assertIn(f"  - S5 scratch {s5_dir}\n", result.stdout)
            self.assertIn("Left behind, the next gate run tries again:", result.stdout)
        with self.subTest(case="audit-role"):
            self.setUp()
            audit = self.shell("role=audit\nexit 0", containers=NEVER, network=NEVER)
            self.assertEqual(audit.returncode, 1, audit.stdout)
            self.assertIn("cleanup NOT CONFIRMED (", audit.stdout)
            self.assertIn("Left behind:\n", audit.stdout)
            self.assertNotIn("the next gate run tries again", audit.stdout)


class CleanupSummaryTests(unittest.TestCase):
    @staticmethod
    def report(run, status=0, **cleanup):
        return {"run": run, "role": "test", "slot": 1, "status": status, "elapsed_s": 9, "test_elapsed_s": 5, "gates": ["activity"], **cleanup}

    def summary(self, *reports):
        folder = make_fixture_dir(self, "gate-summary-")
        for report in reports:
            (folder / f"{report['run']}.json").write_text(json.dumps(report))
        result = subprocess.run([sys.executable, "-B", plan.__file__, "summarize", str(folder)], capture_output=True, text=True, check=False)
        return result.returncode, result.stdout

    def test_each_group_says_how_its_tests_and_its_cleanup_ended(self):
        good = self.report("r-1", cleanup="ok", cleanup_s=29, cleanup_issues=[])
        slow = self.report("r-2", cleanup="not confirmed", cleanup_s=61, cleanup_issues=["network checklist-gates-r-2-net"])
        dead = self.report("r-3", cleanup="not finished")
        red = self.report("r-4", status=101, cleanup="ok", cleanup_s=1, cleanup_issues=[])
        code, text = self.summary(good, slow)
        self.assertEqual(code, 1)
        for line in ("result: tests ok, cleanup ok (29s)", "result: tests ok, cleanup NOT CONFIRMED (61s)",
                     "left behind: network checklist-gates-r-2-net", "  tests: ok in all groups",
                     "  cleanup: NOT CONFIRMED in r-2, so this run does not end with 0"):
            self.assertIn(line, text)
        self.assertEqual(self.summary(good)[0], 0)
        self.assertIn("cleanup NOT FINISHED", self.summary(dead)[1])
        self.assertEqual([self.summary(dead)[0], self.summary(good, red)[0]], [1, 1])
        self.assertIn("  tests: FAILED in r-4", self.summary(good, red)[1])

    def test_a_report_without_a_cleanup_still_counts_its_tests(self):
        """A launcher that started before the change can read reports of the old kind."""
        code, text = self.summary(self.report("r-1"))
        self.assertEqual(code, 0)
        self.assertIn("result: tests ok, cleanup not reported", text)

    def launch(self, worker, *gates):
        dispatcher = LOCAL[LOCAL.index("\ngate_groups() {"):LOCAL.index('\nif [[ ${1:-} == --help')].replace('[[ ! -f $ready ]]', 'false')
        root = make_fixture_dir(self, "gate-launch-")
        (root / "runs/fixture").mkdir(parents=True)
        planner = Path(plan.__file__).read_text()
        return subprocess.run(
            ["bash", "-c", f"set -euo pipefail\nexport CHECKLIST_GATE_PLANNER={quote(planner)}\n{dispatcher}\nrun_gate_groups \"$@\"",
             "--", str(root), "fixture", worker, *gates], capture_output=True, text=True, timeout=20, check=False)

    def test_the_launcher_does_not_end_with_0_when_a_report_says_otherwise(self):
        worker = (
            'mkdir -p "$3/group-reports"\nstate=ok; if [[ $2 == *-2 ]]; then state="not confirmed"; fi\n'
            'printf \'{"run":"%s","status":0,"cleanup":"%s"}\' "$2" "$state" > "$3/group-reports/$2.json"\n')
        result = self.launch(worker, "activity", "s3_backend")
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("cleanup: NOT CONFIRMED in fixture-2", result.stdout)

    def test_isolated_s5_test_failure_keeps_its_exit_code(self):
        for code in (101, 124):
            with self.subTest(code=code):
                worker = (
                    'mkdir -p "$3/group-reports"\n'
                    f'code=0; if [[ $2 == *-s5* ]]; then code={code}; fi\n'
                    'printf \'{"run":"%s","status":%d,"cleanup":"ok"}\' "$2" "$code" > "$3/group-reports/$2.json"\n'
                    'exit "$code"\n')
                result = self.launch(worker, "scenarios")
                self.assertEqual(result.returncode, code, result.stdout + result.stderr)
                self.assertIn("tests: FAILED in fixture-s5", result.stdout)
        worker = (
            'mkdir -p "$3/group-reports"\n'
            'state=ok; if [[ $2 == *-s5* ]]; then state="not confirmed"; fi\n'
            'printf \'{"run":"%s","status":0,"cleanup":"%s"}\' "$2" "$state" > "$3/group-reports/$2.json"\n')
        result = self.launch(worker, "scenarios")
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("cleanup: NOT CONFIRMED in fixture-s5", result.stdout)


if __name__ == "__main__":
    unittest.main()
