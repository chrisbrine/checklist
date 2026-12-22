#!/usr/bin/env python3
"""Service-gate container caps and per-batch fixture cleanup wiring (CL-775)."""

import os
from shlex import quote
import sys
import subprocess
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from service_gates_trash import make_fixture_dir
from test_service_gates import run_lifecycle

REMOTE = Path(__file__).with_name("service-gates-remote.sh").read_text()


def shell_function(name):
    start = REMOTE.index(f"\n{name}() {{") + 1
    return REMOTE[start:REMOTE.index("\n}\n", start) + 3]


def runner_script():
    start = REMOTE.index("<<'SCRIPT'\n") + len("<<'SCRIPT'\n")
    return REMOTE[start:REMOTE.index("\nSCRIPT\n", start) + 1]


CREATE_HARNESS = r"""
set -euo pipefail
lane=/stub-lane name=gate-run slot=2
python3() {
    printf 'helper %s\n' "$*" >&2
    [[ $1 == -B && $2 == /stub-lane/server/scripts/disposable_caps.py && $3 == flags ]] || return 99
    if [[ $* == *broken* ]]; then return 2; fi
    printf '%s\n' --memory "$5" --memory-swap 4296015872 --device-write-bps /dev/md0:48mb --tmpfs /data:size=256m
}
create_resource() { printf 'docker %s\n' "$*"; }
"""


class CreateContainerTests(unittest.TestCase):
    def create(self, command):
        script = CREATE_HARNESS + shell_function("create_container") + command
        return subprocess.run(["bash", "-c", script], capture_output=True, text=True, timeout=20)

    def test_role_routes_memory_and_tmpfs_through_the_budget(self):
        result = self.create('create_container 4096m --role pg --name pg --tmpfs /data -e "X=a b" image -p 1\n')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("helper -B /stub-lane/server/scripts/disposable_caps.py flags --memory 4096m "
                      "--role pg --tmpfs /data", result.stderr)
        self.assertEqual(result.stdout, (
            "docker container create --rm --pull never --memory 4096m --memory-swap 4296015872 "
            "--device-write-bps /dev/md0:48mb --tmpfs /data:size=256m --label org.checklist.test=1 "
            "--label com.docker.compose.project=gate-run --label checklist.service-gates.run=gate-run "
            "--label checklist.service-gates.slot=2 --name pg -e X=a b image -p 1\n"))

    def test_without_role_keeps_memory_swap_equal_and_skips_helper(self):
        result = self.create("create_container 6g --name cargo --tmpfs /gate-run image\n")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotIn("helper", result.stderr)
        self.assertIn("--memory 6g --memory-swap 6g --label", result.stdout)
        self.assertIn("--name cargo --tmpfs /gate-run image", result.stdout)

    def test_helper_failure_creates_nothing(self):
        result = self.create("create_container 4g --role broken --name pg image || echo refused $?\n")
        self.assertEqual(result.stdout, "refused 2\n")

    def test_every_gate_container_names_a_role(self):
        calls = [line for line in REMOTE.splitlines()
                 if "create_container " in line and not line.lstrip().startswith("#")
                 and "create_container()" not in line]
        roles = [line for line in calls if " --role " in line or line.rstrip().endswith("create_container \\")]
        self.assertEqual(len(calls), 5, calls)
        self.assertEqual(len(roles), 5, calls)
        self.assertIn('512m --role garage --name "$garage"', REMOTE)


WATCHER = r"""
root=$PWD run=r work=$PWD/runs/r lane=$PWD pg=dummy pg_port=12345 owned=false
exec 9<>lease
flock -n 9
sleep() { [[ $mode != bad-sleep ]] && command sleep 0.01; }
if [[ $mode == killed ]]; then
    (kill -TERM "$BASHPID") &
else
    watch_fixture_batches </dev/null &
fi
fixture_watch=$!
if [[ $mode == active || $mode == failing || $mode == terminated ]]; then
    for i in {1..120}; do [[ ! -f started ]] || break; command sleep 0.01; done
else
    command sleep 0.1
fi
exit 0
"""


class WatcherExitTests(unittest.TestCase):
    @unittest.skipUnless(sys.platform.startswith("linux"), "Nalgrove slot leases")
    def test_watcher_waits_for_helper_and_distinguishes_early_failure(self):
        import fcntl
        for mode in ("active", "failing", "terminated", "killed", "bad-sleep"):
            with self.subTest(mode=mode):
                root = make_fixture_dir(self, "gate-watch-")
                (root / "runs/r").mkdir(parents=True)
                (root / ".Trash/r").mkdir(parents=True)
                (root / "runs/r/batches-done").write_text("one\n")
                script = root / "server/scripts/fixture_db_cleanup.py"
                script.parent.mkdir(parents=True)
                script.write_text("from pathlib import Path\nimport time\n"
                                  "Path('started').touch()\ntime.sleep(0.4)\nPath('done').touch()\n")
                if mode == "failing":
                    with script.open("a") as stream:
                        stream.write("raise SystemExit(23)\n")
                if mode == "terminated":
                    with script.open("a") as stream:
                        stream.write("import os, signal\nos.kill(os.getpid(), signal.SIGTERM)\n")
                cmd = f"cd {quote(str(root))}\nmode={mode}\n" + WATCHER
                result = run_lifecycle("retry", cmd)
                self.assertEqual(result.returncode, 0 if mode == "active" else 1, result.stdout)
                if mode in ("active", "failing", "terminated"):
                    self.assertTrue((root / "done").exists(), result.stdout)
                if mode != "active":
                    self.assertIn("watcher failed", result.stdout)
                with (root / "lease").open("r+") as lease:
                    fcntl.flock(lease, fcntl.LOCK_EX | fcntl.LOCK_NB)

    @unittest.skipUnless(sys.platform.startswith("linux"), "Nalgrove gate runner")
    def test_failed_build_retires_batch_files_only_after_cleanup(self):
        root = make_fixture_dir(self, "gate-build-")
        work, dest = root / "runs/run", root / ".Trash/run"
        work.mkdir(parents=True)
        dest.mkdir(parents=True)
        header = f"root={quote(str(root))} run=run work={quote(str(work))}\n"
        files = ("cargo-messages.json", "batches-done")
        for name in files:
            (work / name).write_text("partial")
        failed = run_lifecycle("timeout", header + "owned=false; create_container 6g --name cargo")
        self.assertEqual(failed.returncode, 1, failed.stdout)
        self.assertFalse(list(dest.iterdir()))
        result = run_lifecycle("retry", header + "exit 42")
        self.assertEqual(result.returncode, 42, result.stdout)
        for name in files:
            self.assertFalse((work / name).exists())
            self.assertEqual((dest / name).read_text(), "partial")
        (work / files[0]).write_text("again")
        refused = run_lifecycle("retry", header + "exit 0")
        self.assertEqual(refused.returncode, 1, refused.stdout)
        self.assertIn("Could not retire gate batch files", refused.stdout)
        self.assertEqual((work / files[0]).read_text(), "again")
        self.assertEqual((dest / files[0]).read_text(), "partial")


class FixtureBatchTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.work = Path(self.tmp.name)

    def test_runner_marks_each_finished_gate(self):
        root = self.work / "scratch"
        (root / "server/crates/checklist-difftest").mkdir(parents=True)
        (root / "server/target").mkdir()
        tests = self.work / "gate-tests"
        tests.mkdir()
        for gate, status in (("alpha", 0), ("beta", 1)):
            binary = root / "server/target" / gate
            binary.write_text(f"#!/bin/sh\nexit {status}\n")
            binary.chmod(0o755)
            (tests / gate).write_text(f"{gate}\ttests/{gate}.rs\n")
        script = runner_script().replace("/gate-tests/", f"{tests}/").replace("/scratch/server", f"{root}/server")
        script = script.replace("$(rustc --print target-libdir)", "/none")
        env = dict(os.environ, CHECKLIST_GATE_RUN_DIR=str(self.work))
        result = subprocess.run(["bash", "-c", script, "--", "--test", "alpha", "--test", "beta", "--"],
                                capture_output=True, text=True, timeout=20, env=env)
        self.assertEqual(result.returncode, 101, result.stderr)
        self.assertEqual((self.work / "batches-done").read_text(), "alpha\nbeta\n")
        env["CHECKLIST_GATE_RUN_DIR"] = str(self.work / "missing")
        result = subprocess.run(["bash", "-c", script, "--", "--test", "alpha", "--"],
                                capture_output=True, text=True, timeout=20, env=env)
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("Could not notify fixture cleanup after alpha", result.stderr)

    def test_watcher_cleans_once_per_new_batch(self):
        harness = rf"""
            set -euo pipefail
            work={self.work} lane=/stub-lane pg=gate-pg pg_port=20003 ticks=0
            sleep() {{
                ticks=$((ticks + 1))
                case $ticks in
                    2) echo alpha >> "$work/batches-done" ;;
                    4) echo beta >> "$work/batches-done" ;;
                    6) kill -USR1 "$BASHPID" ;;
                esac
            }}
            python3() {{ printf 'cleanup %s\n' "$*"; [[ $ticks != 4 ]]; }}
        """ + shell_function("watch_fixture_batches") + "watch_fixture_batches\n"
        result = subprocess.run(["bash", "-c", harness], capture_output=True, text=True, timeout=20)
        self.assertEqual(result.returncode, 0, result.stderr)
        lines = result.stdout.splitlines()
        self.assertEqual(len(lines), 3, result.stdout)
        self.assertEqual(lines[0], (
            "cleanup -B /stub-lane/server/scripts/fixture_db_cleanup.py --min-idle-seconds 120 "
            "--quiet-seconds 10 -- timeout -k 2 60 docker exec -i gate-pg psql -h 127.0.0.1 -p 20003 "
            "-U postgres -d postgres"))
        self.assertEqual(lines[1], lines[2])
        self.assertIn("cleanup failed; retrying", result.stderr)

    def test_shutdown_between_retries_reports_pending_error(self):
        harness = rf"""
            set -euo pipefail
            work={self.work} lane=/stub-lane pg=gate-pg pg_port=20003 ticks=0
            echo alpha > "$work/batches-done"
            sleep() {{ ticks=$((ticks+1)); if (( ticks == 2 )); then kill -USR1 "$BASHPID"; fi; }}
            python3() {{ return 1; }}
        """ + shell_function("watch_fixture_batches") + "watch_fixture_batches\n"
        result = subprocess.run(["bash", "-c", harness], capture_output=True, text=True, timeout=5)
        self.assertEqual(result.returncode, 1)
        self.assertIn("cleanup failed", result.stderr)

    def test_pgdata_retires_to_the_trash_on_its_own_filesystem(self):
        for bulk in (True, False):
            with self.subTest(bulk=bulk), tempfile.TemporaryDirectory() as base:
                root, hdd = Path(base, "ssd"), Path(base, "hdd")
                (root / ".Trash/run-1").mkdir(parents=True)
                pgdata = (hdd / "runs/run-1/pgdata") if bulk else (root / "runs/run-1/pgdata")
                (pgdata / "data").mkdir(parents=True)
                header = f"set -euo pipefail\nroot={root} run=run-1 pgdata={pgdata} pgdata_bulk={hdd if bulk else ''}\n"
                script = header + shell_function("retire_pgdata") + "retire_pgdata\n"
                result = subprocess.run(["bash", "-c", script], capture_output=True, text=True, timeout=20)
                self.assertEqual(result.returncode, 0, result.stderr)
                trash = (hdd if bulk else root) / ".Trash/run-1/pgdata/data"
                self.assertTrue(trash.is_dir())
                self.assertFalse(pgdata.exists())
                self.assertEqual(bulk, not (hdd / "runs/run-1").exists() and hdd.exists())

    def durable(self, gate):
        script = "set -euo pipefail\n" + shell_function("configure_gates") + f"configure_gates {gate}\n"
        script += 'echo "durable=${has_durable_pg:-unset}"\n'
        result = subprocess.run(["bash", "-c", script], capture_output=True, text=True, timeout=20)
        self.assertEqual(result.returncode, 0, result.stderr)
        return result.stdout.strip()

    def test_gates_reaching_durability_guards_keep_default_durability(self):
        # protect_upgrade (backup_records), the move importer (move_import,
        # move_verify, scenarios) and move_verify's PostgreSQL readiness check
        # refuse fsync, full_page_writes or synchronous_commit off (CL-775, CL-790).
        for gate in ("backup_records", "move_import", "move_verify", "scenarios"):
            with self.subTest(gate=gate):
                self.assertEqual(self.durable(gate), "durable=true")
        for gate in ("identity", "owner_slice", "store_admission", "object_retention", "triages",
                     "server_base", "catalog", "catalog_scoped", "parity_projects",
                     "parity_communication", "parity_media", "parity_storage",
                     "parity_storage_access", "parity_streams", "parity_workflow", "native_cli"):
            with self.subTest(gate=gate):
                self.assertEqual(self.durable(gate), "durable=false")
        switch = REMOTE.index("if ! $has_durable_pg; then")
        self.assertLess(switch, REMOTE.index('disposable_caps.py" pg-args'))
        self.assertLess(REMOTE.index('disposable_caps.py" pg-args'), REMOTE.index('"${pg_settings[@]}"'))

    def test_cleanup_stops_the_watcher_before_reporting(self):
        cleanup = shell_function("cleanup")
        self.assertLess(cleanup.index('kill -USR1 "$fixture_watch"'), cleanup.index("report_memory"))
        start = REMOTE.index("watch_fixture_batches </dev/null &")
        self.assertLess(start, REMOTE.index('"${runner[@]}" </dev/null &'))


if __name__ == "__main__":
    unittest.main()
