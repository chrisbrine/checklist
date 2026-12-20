#!/usr/bin/env python3
"""Tests for the heavy-job launcher (CL-775): parsing, lock, wait, timeout, refusal."""

import fcntl
import json
import os
import subprocess
import sys
import tempfile
import textwrap
import time
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import heavy_budget
import heavy_deploy
import heavy_job
import heavy_pressure

SCRIPTS = Path(__file__).resolve().parent
CALM_IO = "some avg10=1.50 avg60=2.00 avg300=3.00 total=10\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=5\n"
BUSY_IO = "some avg10=85.00 avg60=60.00 avg300=40.00 total=10\nfull avg10=70.00 avg60=50.00 avg300=30.00 total=5\n"
CALM_MEMORY = "some avg10=0.00 avg60=0.00 avg300=0.00 total=1\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=1\n"
MEMINFO = "MemTotal: 62351360 kB\nMemAvailable: {available} kB\nSwapTotal: 33554428 kB\nSwapFree: {swap} kB\n"


class FakeHost:
    """A temporary /proc root with pressure and meminfo files."""

    def __init__(self, root):
        self.root = Path(root)
        (self.root / "pressure").mkdir()
        self.set(CALM_IO)

    def set(self, io, memory=CALM_MEMORY, available_mib=40000, swap_mib=20000):
        (self.root / "pressure/io").write_text(io)
        (self.root / "pressure/memory").write_text(memory)
        (self.root / "meminfo").write_text(MEMINFO.format(available=available_mib * 1024, swap=swap_mib * 1024))


class FakeClock:
    def __init__(self, on_sleep=None):
        self.now, self.on_sleep, self.sleeps = 1_766_181_600.0, on_sleep, []

    def __call__(self):
        return self.now

    def sleep(self, seconds):
        self.sleeps.append(seconds)
        self.now += seconds
        if self.on_sleep:
            self.on_sleep(len(self.sleeps))


class Fixture(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        work = Path(self.tmp.name)
        (work / "proc").mkdir()
        self.host = FakeHost(work / "proc")
        self.lock = work / "heavy.lock"
        self.deploy = work / "deploy-status.json"
        self.env = {"CHECKLIST_HEAVY_HOST": "test-host", "CHECKLIST_HEAVY_LOCK_PATH": str(self.lock),
                    "CHECKLIST_HEAVY_PROC_ROOT": str(self.host.root),
                    "CHECKLIST_HEAVY_DEPLOY_STATUS_FILES": str(self.deploy)}
        self.budget = heavy_budget.load(self.env)
        self.logs = []

    def admission(self, timeout=60, on_sleep=None):
        self.clock = FakeClock(on_sleep)
        return heavy_job.Admission(self.budget, "test", timeout, clock=self.clock, sleep=self.clock.sleep,
                                   log=self.logs.append)


class ParsingTests(Fixture):
    def test_pressure_and_meminfo(self):
        reading = heavy_pressure.read_host(self.host.root)
        self.assertEqual((reading["io_some_avg10"], reading["io_some_avg60"]), (1.5, 2.0))
        self.assertEqual(reading["mem_available_mib"], 40000)
        self.assertEqual(reading["swap_free_mib"], 20000)
        self.assertEqual(heavy_pressure.blockers(self.budget, reading), [])

    def test_malformed_pressure_is_an_error(self):
        for text in ("some avg10=x avg60=1\n", "full avg10=1 avg60=1\n", "weird avg10=1\n", "some total=4\n",
                     "some avg10=1 avg60=1\n\nfull avg10=1 avg60=1\n", "   \n", ""):
            with self.subTest(text=text), self.assertRaises(heavy_pressure.PressureError):
                heavy_pressure.parse_pressure(text)

    def test_each_threshold_blocks(self):
        cases = {
            "io some avg10": dict(io="some avg10=31.00 avg60=2.00 avg300=0 total=1\n"),
            "io some avg60": dict(io="some avg10=1.00 avg60=41.00 avg300=0 total=1\n"),
            "memory some avg10": dict(io=CALM_IO, memory="some avg10=11.00 avg60=0.00 avg300=0 total=1\n"),
            "mem available": dict(io=CALM_IO, available_mib=1000),
            "swap free": dict(io=CALM_IO, swap_mib=100),
        }
        for label, values in cases.items():
            with self.subTest(label=label):
                self.host.set(**values)
                found = heavy_pressure.blockers(self.budget, heavy_pressure.read_host(self.host.root))
                self.assertEqual(len(found), 1, found)
                self.assertTrue(found[0].startswith(label), found)

    def test_budget_host_section_and_overrides(self):
        nalgrove = heavy_budget.load({"CHECKLIST_HEAVY_HOST": "nalgrove", "CHECKLIST_HEAVY_IO_SOME_AVG10_MAX": "20"})
        self.assertEqual(nalgrove["lock_path"], "/srv/scratch/studio/checklist-heavy.lock")
        self.assertEqual(nalgrove["write_device"], "/dev/md0")
        self.assertEqual(nalgrove["io_some_avg10_max"], 20)
        self.assertEqual(nalgrove["roles"]["pg"]["memory"], "4g")
        with self.assertRaises(heavy_budget.BudgetError):
            heavy_budget.load({"CHECKLIST_HEAVY_HOST": "x", "CHECKLIST_HEAVY_POLL_SECONDS": "soon"})

    def test_malformed_budget_file_is_a_budget_error(self):
        for body in ('{"hosts": {}}', '[]', '{"default": 3}', '{"default": {}, "hosts": []}',
                     '{"default": {}, "hosts": {"nalgrove": null}}',
                     '{"default": {}, "hosts": {"test-host": ["bad"]}}', 'not json'):
            with self.subTest(body=body):
                path = Path(self.tmp.name, "budget.json")
                path.write_text(body)
                with self.assertRaises(heavy_budget.BudgetError):
                    heavy_budget.load({"CHECKLIST_HEAVY_BUDGET": str(path), "CHECKLIST_HEAVY_HOST": "nalgrove"})

    def test_sizes(self):
        self.assertEqual(heavy_budget.parse_size("48mb"), 48 << 20)
        self.assertEqual(heavy_budget.parse_size("4g"), 4 << 30)
        with self.assertRaises(heavy_budget.BudgetError):
            heavy_budget.parse_size("4 gigs")

    def test_stamp_is_vancouver_time(self):
        self.assertEqual(heavy_budget.stamp(1_766_181_600), "2:00:00 PM PST")
        self.assertEqual(heavy_budget.stamp(1_752_000_000), "11:40:00 AM PDT")


class WaitTests(Fixture):
    def test_waits_until_pressure_drops(self):
        self.host.set(BUSY_IO)
        admission = self.admission(on_sleep=lambda count: count == 3 and self.host.set(CALM_IO))
        fd, reading = admission.admit()
        heavy_job.release(fd)
        self.assertEqual(reading["io_some_avg10"], 1.5)
        self.assertEqual(len(self.clock.sleeps), 3)
        self.assertTrue(any("waiting: io some avg10 85.0 %" in line for line in self.logs), self.logs)
        self.assertIn("admitted", self.logs[-1])

    def test_timeout_when_pressure_stays_high(self):
        self.host.set(BUSY_IO)
        admission = self.admission(timeout=40)
        with self.assertRaises(heavy_job.TimedOut):
            admission.wait_for_headroom()
        self.assertEqual(sum(self.clock.sleeps), 40)

    def test_refuses_without_pressure_files(self):
        (self.host.root / "pressure/io").unlink()
        with self.assertRaises(heavy_job.Refused):
            self.admission().wait_for_headroom()


DEPLOY_RUNNING = {"run_id": "45c75101-989a-4334-8185-d05386b191c2", "state": "running",
                  "stage": "protected_point", "started_at": "2025-12-19T21:55:00Z", "finished_at": None}


class DeployTests(Fixture):
    def write_deploy(self, **changes):
        self.deploy.write_text(json.dumps({**DEPLOY_RUNNING, **changes}))

    def test_active_and_finished_runs(self):
        now = 1_766_181_600  # 2:00 PM PST, five minutes after the run started
        self.assertIsNone(heavy_deploy.blocker(self.budget, now))
        self.write_deploy()
        self.assertEqual(heavy_deploy.blocker(self.budget, now),
                         "deploy run 45c75101 running (stage protected_point, started 1:55:00 PM PST)")
        for changes in ({"state": "succeeded"}, {"state": "failed"}, {"state": "succeeded_web_closed"},
                        {"finished_at": "2025-12-19T22:00:00Z"}):
            with self.subTest(changes=changes):
                self.write_deploy(**changes)
                self.assertIsNone(heavy_deploy.blocker(self.budget, now))
        self.write_deploy(state="starting")
        self.assertIn("starting", heavy_deploy.blocker(self.budget, now))
        self.assertIsNone(heavy_deploy.blocker(self.budget, now + 7 * 3600), "stale status is ignored")
        self.deploy.write_text("{not json")
        self.assertIn("unreadable", heavy_deploy.blocker(self.budget, now))

    def test_admission_waits_for_the_deploy_run(self):
        self.write_deploy(started_at="2099-01-01T00:00:00Z")
        admission = self.admission(on_sleep=lambda count: count == 2 and self.write_deploy(state="succeeded"))
        admission.wait_for_headroom()
        self.assertEqual(len(self.clock.sleeps), 2)
        self.assertTrue(any("waiting: deploy run 45c75101 running" in line for line in self.logs), self.logs)


class LockOrderTests(Fixture):
    """The lock is never held while waiting on pressure, headroom or a deploy run (CL-777 finding 8de32d77)."""

    def lock_is_free(self):
        probe = os.open(self.lock, os.O_RDWR | os.O_CREAT, 0o666)
        try:
            fcntl.flock(probe, fcntl.LOCK_EX | fcntl.LOCK_NB)
            return True
        except BlockingIOError:
            return False
        finally:
            os.close(probe)

    def test_active_deploy_wait_does_not_hold_the_lock(self):
        self.deploy.write_text(json.dumps({**DEPLOY_RUNNING, "started_at": "2099-01-01T00:00:00Z"}))
        free = []

        def on_sleep(count):
            free.append(self.lock_is_free())
            if count == 3:
                self.deploy.write_text(json.dumps({**DEPLOY_RUNNING, "state": "succeeded"}))

        fd, _reading = self.admission(on_sleep=on_sleep).admit()
        self.assertEqual(free, [True, True, True])
        self.assertFalse(self.lock_is_free())
        heavy_job.release(fd)
        self.assertEqual(self.lock.read_text(), "")

    def test_deploy_starting_while_waiting_for_the_lock_releases_it_again(self):
        holder = os.open(self.lock, os.O_RDWR | os.O_CREAT, 0o666)
        fcntl.flock(holder, fcntl.LOCK_EX)
        free_after_release = []

        def on_sleep(count):
            if count == 1:  # the deploy starts and the other job ends
                self.deploy.write_text(json.dumps({**DEPLOY_RUNNING, "started_at": "2099-01-01T00:00:00Z"}))
                os.close(holder)
            elif count == 2:
                free_after_release.append(self.lock_is_free())
                self.deploy.write_text(json.dumps({**DEPLOY_RUNNING, "state": "succeeded"}))

        fd, _reading = self.admission(on_sleep=on_sleep).admit()
        heavy_job.release(fd)
        self.assertEqual(free_after_release, [True])
        self.assertTrue(any("released the lock again: deploy run 45c75101" in line for line in self.logs), self.logs)
        self.assertIn("admitted", self.logs[-1])


class LockTests(Fixture):
    def test_lock_excludes_and_reports_holder(self):
        holder = os.open(self.lock, os.O_RDWR | os.O_CREAT, 0o666)
        self.addCleanup(os.close, holder)
        fcntl.flock(holder, fcntl.LOCK_EX)
        os.write(holder, b'{"label": "other job"}\n')
        released = lambda count: count == 2 and fcntl.flock(holder, fcntl.LOCK_UN)
        admission = self.admission(on_sleep=released)
        fd = admission.acquire()
        self.addCleanup(os.close, fd)
        self.assertEqual(len(self.clock.sleeps), 2)
        self.assertTrue(any("held by" in line and "other job" in line for line in self.logs), self.logs)
        self.assertEqual(json.loads(self.lock.read_text())["label"], "test")
        self.assertEqual(self.lock.stat().st_mode & 0o777, 0o666)

    def test_lock_timeout_runs_nothing(self):
        holder = os.open(self.lock, os.O_RDWR | os.O_CREAT, 0o666)
        self.addCleanup(os.close, holder)
        fcntl.flock(holder, fcntl.LOCK_EX)
        with self.assertRaises(heavy_job.TimedOut):
            self.admission(timeout=30).acquire()

    def test_refuses_unusable_lock_path(self):
        self.budget["lock_path"] = str(Path(self.tmp.name, "missing", "heavy.lock"))
        with self.assertRaises(heavy_job.Refused):
            self.admission().acquire()


class CommandTests(Fixture):
    """End-to-end runs of the launcher as agents call it."""

    def launch(self, *args, env=None):
        environment = dict(os.environ, **self.env, CHECKLIST_HEAVY_POLL_SECONDS="0.05")
        environment.pop(heavy_job.HELD_ENV, None)
        environment.update(env or {})
        return subprocess.Popen([str(SCRIPTS / "heavy-job"), *args], env=environment, text=True,
                                stdout=subprocess.PIPE, stderr=subprocess.PIPE)

    def test_two_jobs_are_serialized(self):
        marks = Path(self.tmp.name, "marks")
        job = textwrap.dedent(f"""
            import sys, time
            with open({str(marks)!r}, "a") as out: out.write(f"start {{sys.argv[1]}} {{time.time()}}\\n")
            time.sleep(0.4)
            with open({str(marks)!r}, "a") as out: out.write(f"end {{sys.argv[1]}} {{time.time()}}\\n")
        """)
        runs = [self.launch("--label", name, "--", sys.executable, "-c", job, name) for name in ("one", "two")]
        for run in runs:
            _out, err = run.communicate(timeout=30)
            self.assertEqual(run.returncode, 0, err)
        events = [line.split()[:2] for line in marks.read_text().splitlines()]
        self.assertEqual([kind for kind, _ in events], ["start", "end", "start", "end"])
        self.assertEqual(events[0][1], events[1][1])

    def test_status_and_record(self):
        record = Path(self.tmp.name, "record.jsonl")
        run = self.launch("--label", "fails", "--record", str(record), "--", "sh", "-c", "exit 3")
        _out, err = run.communicate(timeout=30)
        self.assertEqual(run.returncode, 3, err)
        self.assertRegex(err, r"finished status 3; waited \d+ s, ran \d+ s")
        entry = json.loads(record.read_text())
        self.assertEqual((entry["label"], entry["status"]), ("fails", 3))
        self.assertEqual(self.lock.read_text(), "", "released lock keeps no stale holder")
        self.assertRegex(entry["started"], r"^\d{1,2}:\d{2}:\d{2} [AP]M [A-Z]{3}$")

    def test_timeout_exit_code_and_no_command_refusal(self):
        busy = self.launch("--timeout", "0.2", "--", "true", env={"CHECKLIST_HEAVY_IO_SOME_AVG10_MAX": "-1"})
        _out, err = busy.communicate(timeout=30)
        self.assertEqual(busy.returncode, heavy_job.EXIT_TIMEOUT, err)
        self.assertIn("timed out, nothing ran", err)
        bad = Path(self.tmp.name, "bad-budget.json")
        bad.write_text('{"hosts": {}}')
        refused = self.launch("--", "true", env={"CHECKLIST_HEAVY_BUDGET": str(bad)})
        _out, err = refused.communicate(timeout=30)
        self.assertEqual(refused.returncode, heavy_job.EXIT_REFUSED, err)
        self.assertIn("needs a \"default\" object", err)
        bad.write_text('{"default": {}, "hosts": {"test-host": null}}')
        bad_host = self.launch("--", "true", env={"CHECKLIST_HEAVY_BUDGET": str(bad)})
        _out, err = bad_host.communicate(timeout=30)
        self.assertEqual(bad_host.returncode, heavy_job.EXIT_REFUSED, err)
        self.assertIn("host 'test-host' must be an object", err)
        (self.host.root / "pressure/io").write_text("some avg10=1 avg60=1\n\n")
        blank = self.launch("--", "true")
        _out, err = blank.communicate(timeout=30)
        self.assertEqual(blank.returncode, heavy_job.EXIT_REFUSED, err)
        self.assertIn("unexpected pressure line", err)
        self.host.set(CALM_IO)
        empty = self.launch("--")
        _out, err = empty.communicate(timeout=30)
        self.assertEqual(empty.returncode, heavy_job.EXIT_REFUSED, err)
        self.assertIn("refused: no command", err)

    def test_launcher_waits_for_a_deploy_without_holding_the_lock(self):
        self.deploy.write_text(json.dumps({**DEPLOY_RUNNING, "started_at": "2099-01-01T00:00:00Z"}))
        run = self.launch("--label", "waits", "--timeout", "30", "--", "true")
        time.sleep(0.5)  # startup plus several 0.05 s polls while the deploy is active
        probe = os.open(self.lock, os.O_RDWR | os.O_CREAT, 0o666)
        try:
            fcntl.flock(probe, fcntl.LOCK_EX | fcntl.LOCK_NB)
            fcntl.flock(probe, fcntl.LOCK_UN)
        finally:
            os.close(probe)
        self.deploy.write_text(json.dumps({**DEPLOY_RUNNING, "state": "succeeded"}))
        _out, err = run.communicate(timeout=30)
        self.assertEqual(run.returncode, 0, err)
        self.assertIn("waiting: deploy run 45c75101", err)

    def test_nested_call_runs_inside_the_held_lock(self):
        inner = [str(SCRIPTS / "heavy-job"), "--timeout", "1", "--", "true"]
        run = self.launch("--label", "outer", "--", *inner)
        _out, err = run.communicate(timeout=30)
        self.assertEqual(run.returncode, 0, err)
        self.assertIn("already admitted as outer", err)

    def test_check_mode_takes_no_lock(self):
        run = self.launch("--check")
        out, err = run.communicate(timeout=30)
        self.assertEqual(run.returncode, 0, err)
        self.assertIn("io some avg10 1.5 % avg60 2.0 %", out)
        self.assertIn("would admit", out)
        self.host.set(BUSY_IO)
        run = self.launch("--check")
        out, err = run.communicate(timeout=30)
        self.assertEqual(run.returncode, 1, err)
        self.assertIn("would wait: io some avg10 85.0 %", out)
        self.host.set(CALM_IO)
        self.deploy.write_text(json.dumps({**DEPLOY_RUNNING, "started_at": "2099-01-01T00:00:00Z"}))
        out, _err = self.launch("--check").communicate(timeout=30)
        self.assertIn("would wait: deploy run 45c75101 running (stage protected_point", out)
        self.assertFalse(self.lock.exists())


if __name__ == "__main__":
    unittest.main()
