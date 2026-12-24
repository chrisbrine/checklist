#!/usr/bin/env python3
"""Tests for batches-done ownership, watcher diagnostics, store_admission staging and cleanup resilience (CL-822)."""

import contextlib
import io
import json
import os
from pathlib import Path
import re
from shlex import quote
import subprocess
import sys
import tempfile
import textwrap
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
import fixture_db_cleanup
from service_gates_trash import make_fixture_dir
from test_service_gates import run_lifecycle
from test_service_gates_caps import REMOTE, runner_script, shell_function

STAGE_SHIM = textwrap.dedent("""
    import io, shutil, sys
    from pathlib import Path
    from unittest.mock import patch
    messages = sys.argv.pop(1)
    with patch.object(Path, "open", return_value=io.StringIO(messages)), \\
         patch.object(Path, "mkdir"), \\
         patch.object(Path, "write_text", autospec=True, side_effect=lambda p, t: print(p, t.strip())), \\
         patch.object(shutil, "copy2", side_effect=lambda s, d: print(s, d)):
        exec(sys.stdin.read(), {})
""")

CHUNK_FAKE_PSQL = textwrap.dedent("""
    import json, re, sys
    path, args = sys.argv[1], sys.argv[2:]
    data = json.load(open(path))
    if "-c" in args:
        for name, row in sorted(data["dbs"].items()):
            print("\\t".join([name, *map(str, row)]))
    else:
        script = sys.stdin.read()
        data["scripts"].append(script)
        for name in re.findall(r'DROP DATABASE IF EXISTS "([^"]+)";', script):
            data["dbs"].pop(name, None)
        json.dump(data, open(path, "w"))
""")

BUSY_FAKE_PSQL = textwrap.dedent("""
    import json, re, sys
    path, args = sys.argv[1], sys.argv[2:]
    data = json.load(open(path))
    if "-c" in args:
        data["queries"] += 1
        json.dump(data, open(path, "w"))
        for name, row in sorted(data["dbs"].items()):
            print("\\t".join([name, *map(str, row)]))
    else:
        script = sys.stdin.read()
        data["scripts"].append(script)
        if not data.get("connected_once"):
            data["connected_once"] = True
            data["dbs"]["identity_a"][0] = 1
        for name in re.findall(r'DROP DATABASE IF EXISTS "([^"]+)";', script):
            if data["dbs"].get(name, [0])[0]:
                print(f'ERROR: database "{name}" is being accessed by other users', file=sys.stderr)
                json.dump(data, open(path, "w"))
                sys.exit(3)
            data["dbs"].pop(name, None)
        json.dump(data, open(path, "w"))
""")


def prepare_root_runner_fixture(work, gate):
    root = work / "scratch"
    (root / "server/crates/checklist-difftest").mkdir(parents=True)
    (root / "server/target").mkdir()
    tests = work / "gate-tests"
    tests.mkdir()
    binary = root / "server/target" / gate
    binary.write_text("#!/bin/sh\nexit 0\n")
    binary.chmod(0o755)
    (tests / gate).write_text(f"{gate}\ttests/{gate}.rs\n")
    fake_bin = work / "bin"
    fake_bin.mkdir()
    setpriv_log = work / "setpriv.log"
    stub = fake_bin / "setpriv"
    stub.write_text(
        "#!/usr/bin/env bash\n"
        f'printf "%s\\n" "$*" >> "{setpriv_log}"\n'
        'while [[ $1 != -- ]]; do shift; done\n'
        'shift\nexec "$@"\n'
    )
    stub.chmod(0o755)
    script = runner_script().replace("/gate-tests/", f"{tests}/").replace("/scratch/server", f"{root}/server")
    return script.replace("$(rustc --print target-libdir)", "/none"), fake_bin, setpriv_log


class BatchesDoneAndWatcherTests(unittest.TestCase):
    def test_root_runner_writes_batches_done_and_timings_as_gate_user_under_umask_077(self):
        with tempfile.TemporaryDirectory() as folder:
            work = Path(folder)
            script, fake_bin, setpriv_log = prepare_root_runner_fixture(work, "parity_media")
            env = dict(
                os.environ,
                PATH=f"{fake_bin}:{os.environ.get('PATH', '/usr/bin:/bin')}",
                CHECKLIST_GATE_RUN_DIR=str(work),
                CHECKLIST_GATE_USER="1000:1000",
                CHECKLIST_GATE_ASSEMBLIES="parity_media",
            )
            result = subprocess.run(
                ["bash", "-c", "umask 077\n" + script, "--", "--test", "parity_media", "--"],
                capture_output=True, text=True, timeout=20, env=env,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual((work / "batches-done").read_text(), "parity_media\n")
            self.assertEqual((work / "gate-timings").read_text().strip().split("\t")[:2], ["parity_media", "ok"])
            invocations = setpriv_log.read_text().splitlines()
            for target in ("batches-done", "gate-timings"):
                self.assertTrue(
                    any("--reuid 1000 --regid 1000 --clear-groups -- tee -a" in line
                        and target in line for line in invocations),
                    invocations,
                )

    def test_watcher_explains_unreadable_batches_done_and_exit_code(self):
        with tempfile.TemporaryDirectory() as folder:
            work = Path(folder)
            batches = work / "batches-done"
            batches.write_text("parity_media\n")
            batches.chmod(0o000)
            try:
                harness = (
                    f"set -euo pipefail\nwork={quote(str(work))} lane=/stub pg=pg pg_port=20000\n"
                    "sleep() { :; }\n" + shell_function("watch_fixture_batches") + "watch_fixture_batches\n"
                )
                result = subprocess.run(["bash", "-c", harness], capture_output=True, text=True, timeout=10)
                if os.geteuid() != 0:
                    self.assertEqual(result.returncode, 1)
                    self.assertIn("Fixture cleanup watcher could not read", result.stderr)
            finally:
                batches.chmod(0o600)

    def test_cleanup_reports_watcher_exit_code_and_early_termination(self):
        cmd = (
            "root=$PWD run=r work=$PWD/runs/r lane=$PWD pg=dummy pg_port=12345 owned=false\n"
            "(exit 7) &\nfixture_watch=$!\ncommand sleep 0.05\nexit 0\n"
        )
        result = run_lifecycle("retry", cmd)
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn("was not running at shutdown", result.stdout)
        self.assertIn("Fixture cleanup watcher failed for checklist-gates-control-flow (exit 7).", result.stdout)

    def test_retire_stopped_containers_accepts_multidigit_group_runs(self):
        match = re.search(r"local run_pattern='([^']+)'", REMOTE)
        self.assertIsNotNone(match)
        pattern = re.compile(match.group(1))
        base = "checklist-gates-11111111-1111-4111-8111-111111111111"
        for good in (base, f"{base}-1", f"{base}-12", f"{base}-12-retry", f"{base}-s5", f"{base}-s5-retry"):
            self.assertIsNotNone(pattern.match(good), good)
        for bad in (f"{base}-0", f"{base}-02", f"{base}-extra"):
            self.assertIsNone(pattern.match(bad), bad)

    def test_pg_startup_uses_nosync_initdb_only_for_non_durable_and_waits_120s(self):
        start = REMOTE.index("    pg_settings=()\n    pg_initdb_env=()")
        block = REMOTE[start:REMOTE.index("    timeout -k 2 30 docker start", start)]
        snippet = block[block.index("    if ! $has_durable_pg; then"):]
        for durable, expected in (("false", "-e POSTGRES_INITDB_ARGS=--no-sync"), ("true", "")):
            with self.subTest(has_durable_pg=durable):
                harness = (
                    f"set -euo pipefail\nhas_durable_pg={durable} lane=/stub pg=pg network=n "
                    "pgdata=/d pg_storage=hdd-bulk pg_image=postgres:19-alpine pg_port=20000\n"
                    "pg_settings=(); pg_initdb_env=()\n"
                    "python3() { printf '%s\\n' -c fsync=off; }\n"
                    "create_container() { printf '%s\\n' \"$*\"; }\n" + snippet
                )
                res = subprocess.run(["bash", "-c", harness], capture_output=True, text=True, timeout=10)
                self.assertEqual(res.returncode, 0, res.stderr)
                if expected:
                    self.assertIn(expected, res.stdout)
                else:
                    self.assertNotIn("POSTGRES_INITDB_ARGS", res.stdout)
        self.assertIn('until_ready 120 timeout 3 docker exec "$pg" pg_isready', REMOTE)


class StoreAdmissionPrebuiltTests(unittest.TestCase):
    def test_stage_artifacts_captures_store_admission_binary(self):
        stage_fn = REMOTE[REMOTE.index("\nstage_gate_artifacts() {"):REMOTE.index("\nroot=$1")]
        messages = [
            {
                "reason": "compiler-artifact",
                "profile": {"test": True},
                "target": {"kind": ["lib"], "name": "checklist_store_runtime"},
                "executable": "/scratch/server/target/debug/deps/checklist_store_runtime-exact",
            },
            {
                "reason": "compiler-artifact",
                "target": {
                    "kind": ["test"],
                    "name": "store_admission",
                    "src_path": "/scratch/server/crates/checklist-difftest/tests/store_admission.rs",
                },
                "executable": "/scratch/server/target/debug/deps/store_admission-exact",
            },
        ]
        payload = "\n".join(map(json.dumps, messages))
        stub = f"python3() {{ shift; command python3 -B -c {quote(STAGE_SHIM)} {quote(payload)} \"$@\"; }}\n"
        cmd = stub + stage_fn + "\nlane=/fixed; shared=/run; work=/leader\nstage_gate_artifacts 0 1 store-admission store_admission\n"
        result = subprocess.run(["bash", "-ec", cmd], capture_output=True, text=True, timeout=15)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(
            "/run/artifacts/tests/store-admission debug/deps/checklist_store_runtime-exact",
            result.stdout,
        )
        self.assertIn(
            "/fixed/server/target/debug/deps/checklist_store_runtime-exact "
            "/run/artifacts/target/debug/deps/checklist_store_runtime-exact",
            result.stdout,
        )

    def test_runner_exports_prebuilt_store_admission_bin(self):
        source = REMOTE.split("\nrun_gate_binary() {", 1)[1].split("\nresolve_parity_cases()", 1)[0]
        with tempfile.TemporaryDirectory() as folder:
            tests = Path(folder) / "gate-tests"
            tests.mkdir()
            (tests / "store-admission").write_text("debug/deps/checklist_store_runtime-exact\n")
            fn = ("run_gate_binary() {" + source).replace("/gate-tests/", f"{tests}/")
            harness = (
                "\ntarget=/scratch/server/target\n"
                "probe() { printf 'bin=%s\\n' \"${CHECKLIST_STORE_ADMISSION_BIN:-unset}\"; }\n"
                "run_gate_binary store_admission probe\n"
            )
            env_res = subprocess.run(["bash", "-euc", fn + harness], capture_output=True, text=True, timeout=10)
            self.assertEqual(env_res.returncode, 0, env_res.stderr)
            self.assertEqual(
                env_res.stdout.strip(),
                "bin=/scratch/server/target/debug/deps/checklist_store_runtime-exact",
            )


class FixtureCleanupResilienceTests(unittest.TestCase):
    def test_sample_sql_coalesces_null_database_size(self):
        self.assertIn("coalesce(pg_database_size(d.oid), 0)", fixture_db_cleanup.SAMPLE_SQL)

    def test_chunked_drops_stop_at_budget_and_defer_remaining_idle_dbs(self):
        root = make_fixture_dir(self, "cleanup-chunk-")
        state, fake = root / "state.json", root / "psql.py"
        fake.write_text(CHUNK_FAKE_PSQL)
        dbs = {f"identity_{i:02d}": [0, 10, 3600, 10 << 20] for i in range(10)}
        state.write_text(json.dumps({"dbs": dbs, "scripts": []}))
        ticks = iter([0.0, 25.0, 50.0, 75.0])
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            rc = fixture_db_cleanup.main(
                ["--chunk-size", "3", "--drop-budget-seconds", "40", "--", sys.executable, str(fake), str(state)],
                sleep=lambda _s: None,
                clock=lambda: next(ticks),
            )
        self.assertEqual(rc, 0, err.getvalue())
        after = json.loads(state.read_text())
        self.assertEqual((len(after["scripts"]), len(after["dbs"])), (2, 4))
        self.assertIn("dropped 6 idle fixture databases (60 MiB)", out.getvalue())
        self.assertIn("deferred 4 idle for next pass", out.getvalue())

    def test_real_psql_exit_3_on_busy_db_retries_remaining_idle_dbs(self):
        root = make_fixture_dir(self, "cleanup-busy-")
        state, fake = root / "state.json", root / "psql.py"
        fake.write_text(BUSY_FAKE_PSQL)
        dbs = {
            "identity_a": [0, 10, 3600, 10 << 20],
            "identity_b": [0, 10, 3600, 10 << 20],
        }
        state.write_text(json.dumps({"dbs": dbs, "queries": 0, "scripts": []}))
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            rc = fixture_db_cleanup.main(
                ["--", sys.executable, str(fake), str(state)],
                sleep=lambda _s: None,
            )
        self.assertEqual(rc, 0, err.getvalue())
        after = json.loads(state.read_text())
        self.assertEqual(list(after["dbs"].keys()), ["identity_a"])
        self.assertIn("dropped 1 idle fixture databases (10 MiB)", out.getvalue())
        self.assertIn("still present (connected or busy): identity_a", out.getvalue())


if __name__ == "__main__":
    unittest.main()
