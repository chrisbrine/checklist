#!/usr/bin/env python3
"""Tests for the idle fixture database cleanup (CL-775), against a fake psql."""

import contextlib
import io
import json
import sys
import textwrap
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))
import fixture_db_cleanup
from service_gates_trash import make_fixture_dir

# The fake keeps its databases in a JSON file. Each sample query bumps the
# "queries" count; "changes" lists rows to apply after the first sample.
FAKE_PSQL = textwrap.dedent("""
    import json, re, sys
    state_path, args = sys.argv[1], sys.argv[2:]
    state = json.load(open(state_path))
    state["calls"].append(args)
    if "-c" in args:
        if state.get("fail"):
            sys.exit("psql: connection refused")
        if state["queries"] == 1:
            for name, row in state.pop("changes", {}).items():
                state["dbs"][name] = row
        state["queries"] += 1
        for name, row in sorted(state["dbs"].items()):
            print("\\t".join([name, *map(str, row)]))
    else:
        script = sys.stdin.read()
        state["scripts"].append(script)
        for name in re.findall(r'DROP DATABASE IF EXISTS "((?:[^"]|"")+)";', script):
            name = name.replace('""', '"')
            if state["dbs"].get(name, [0])[0]:
                print(f"ERROR: database {name} is being accessed by other users", file=sys.stderr)
            else:
                state["dbs"].pop(name, None)
    json.dump(state, open(state_path, "w"))
""")

IDLE = [0, 120, 3600, 50 << 20]


class CleanupTests(unittest.TestCase):
    def setUp(self):
        root = make_fixture_dir(self, "fixture-cleanup-")
        self.state = root / "state.json"
        fake = root / "psql.py"
        fake.write_text(FAKE_PSQL)
        self.psql = [sys.executable, str(fake), str(self.state)]

    def run_cleanup(self, dbs, *extra, changes=None, fail=False):
        self.state.write_text(json.dumps({"dbs": dbs, "changes": changes or {}, "queries": 0,
                                          "calls": [], "scripts": [], "fail": fail}))
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            status = fixture_db_cleanup.main([*extra, "--", *self.psql], sleep=lambda _seconds: None)
        result = json.loads(self.state.read_text())
        return status, out.getvalue(), err.getvalue(), result

    def test_drops_only_idle_fixtures(self):
        dbs = {
            "identity_a1": IDLE,
            "core_a_42": IDLE,
            "identity_busy": [1, 5, 3600, 1],
            "identity_recent": [0, 5, 30, 1],
            "identity_tpl_9": IDLE,
            "checklist_2b": IDLE,
            "postgres": IDLE,
            "customer_data": IDLE,
            'move_"odd"': IDLE,
        }
        status, out, err, state = self.run_cleanup(dbs)
        self.assertEqual(status, 0, err)
        self.assertEqual(sorted(set(dbs) - set(state["dbs"])), ["core_a_42", "identity_a1", 'move_"odd"'])
        self.assertIn("dropped 3 idle fixture databases (150 MiB)", out)
        script = state["scripts"][0]
        self.assertNotIn("FORCE", script.upper())
        self.assertIn('DROP DATABASE IF EXISTS "move_""odd""";', script)

    def test_activity_between_samples_keeps_database(self):
        changes = {"identity_writes": [0, 121, 3600, 1], "identity_connects": [1, 120, 3600, 1]}
        dbs = {"identity_writes": IDLE, "identity_connects": IDLE, "identity_quiet": IDLE}
        status, _out, err, state = self.run_cleanup(dbs, changes=changes)
        self.assertEqual(status, 0, err)
        self.assertEqual(sorted(state["dbs"]), ["identity_connects", "identity_writes"])

    def test_connection_at_drop_time_is_reported_not_forced(self):
        self.state.write_text(json.dumps({"dbs": {"identity_race": IDLE}, "queries": 0, "calls": [], "scripts": []}))
        original = fixture_db_cleanup.run_psql

        def connect_before_drop(psql, sql=None, script=None):
            if script:
                data = json.loads(self.state.read_text())
                data["dbs"]["identity_race"] = [1, 120, 3600, 1]
                self.state.write_text(json.dumps(data))
            return original(psql, sql, script)

        out_buffer = io.StringIO()
        with mock.patch.object(fixture_db_cleanup, "run_psql", connect_before_drop), \
                contextlib.redirect_stdout(out_buffer):
            status = fixture_db_cleanup.main(["--", *self.psql], sleep=lambda _seconds: None)
        self.assertEqual(status, 0)
        self.assertIn("still present (connected or busy): identity_race", out_buffer.getvalue())

    def test_dry_run_patterns_keep_and_limits(self):
        dbs = {"identity_a": IDLE, "identity_b": IDLE, "cl669_x": IDLE, "fixture_keepme": IDLE}
        status, out, _err, state = self.run_cleanup(
            dbs, "--dry-run", "--pattern", "cl669_*", "--keep", "fixture_keep*")
        self.assertEqual((status, state["scripts"]), (0, []))
        self.assertIn("would drop 3 idle fixture databases (150 MiB): cl669_x identity_a identity_b", out)
        status, _out, _err, state = self.run_cleanup(dbs, "--max-drops", "1")
        self.assertEqual(sorted(state["dbs"]), ["cl669_x", "identity_a", "identity_b"])
        status, _out, _err, state = self.run_cleanup(dbs, "--min-idle-seconds", "7200")
        self.assertEqual(len(state["dbs"]), 4)

    def test_psql_failure_refuses(self):
        status, _out, err, state = self.run_cleanup({"identity_a": IDLE}, fail=True)
        self.assertEqual(status, 2)
        self.assertIn("connection refused", err)
        self.assertEqual(state["scripts"], [])

    def test_query_flags(self):
        _status, _out, _err, state = self.run_cleanup({"identity_a": IDLE})
        query = state["calls"][0]
        self.assertEqual(query[:5], ["-X", "-q", "-v", "ON_ERROR_STOP=1", "-A"])
        self.assertIn("pg_stat_activity", query[-1])
        self.assertIn(["-X", "-q", "-v", "ON_ERROR_STOP=1", "-f", "-"], state["calls"])

    def test_failed_or_ineffective_drop_is_not_success(self):
        original = fixture_db_cleanup.run_psql
        for code in (0, 3):
            def failed(psql, sql=None, script=None, code=code):
                if script:
                    return mock.Mock(returncode=code, stderr="refused")
                return original(psql, sql, script)

            with self.subTest(code=code), mock.patch.object(fixture_db_cleanup, "run_psql", failed):
                status, _, err, _ = self.run_cleanup({"fixture_left": IDLE})
                self.assertEqual(status, 2)
                self.assertIn("1 still idle", err)
                self.assertIn("refused", err)


if __name__ == "__main__":
    unittest.main()
