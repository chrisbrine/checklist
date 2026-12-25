#!/usr/bin/env python3
"""Affected-check planner tests for server/scripts Python tests (CL-775)."""

import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from affected import WorkspaceRoutes, plan
from affected_paths import workspace_packages
from affected_scripts import SERVER, script_tests
from test_affected import PACKAGES, ROOT

SERVICE_GATE_TESTS = [
    "test_service_gates",
    "test_service_gates_audit",
    "test_service_gates_audit_safety",
    "test_service_gates_caps",
    "test_service_gates_cleanup",
    "test_service_gates_inventory",
    "test_service_gates_pg_tools",
    "test_service_gates_plan",
    "test_service_gates_slow_cleanup",
    "test_service_gates_trash",
]


def unittest_command(test):
    return ["python3", "-B", "-m", "unittest", "discover", "-s", "scripts", "-p", f"{test}.py"]


class ScriptRuleTests(unittest.TestCase):
    def test_owned_scripts_select_their_tests(self):
        cases = {
            "heavy_job.py": ["test_heavy_job"],
            "heavy-job": ["test_heavy_job"],
            "heavy_pressure.py": ["test_heavy_job"],
            "heavy_deploy.py": ["test_heavy_job"],
            "heavy_budget.py": ["test_disposable_caps", "test_heavy_job"],
            "heavy_budget.json": ["test_disposable_caps", "test_heavy_job"],
            "disposable_caps.py": ["test_disposable_caps", "test_service_gates_caps"],
            "fixture_db_cleanup.py": ["test_fixture_db_cleanup", "test_service_gates_caps"],
            "retire_test_builds.py": ["test_retire_test_builds"],
            "service-gates-remote.sh": ["test_affected_service_gates", *SERVICE_GATE_TESTS],
            "service-gates.sh": ["test_affected_service_gates", *SERVICE_GATE_TESTS],
            "service-gates-rust.Dockerfile": ["test_service_gates_audit", "test_service_gates_audit_safety"],
            "service_gates_audit.py": ["test_service_gates_audit", "test_service_gates_audit_safety"],
            "service_gates_audit_io.py": ["test_service_gates_audit", "test_service_gates_audit_safety"],
            "service_gates_trash.py": sorted([
                *SERVICE_GATE_TESTS,
                "test_affected_inputs",
                "test_retire_test_builds",
                "test_sqlx_watch",
            ]),
            "test_heavy_job.py": ["test_heavy_job"],
            "test_service_gates_caps.py": ["test_service_gates_caps"],
        }
        for name, expected in cases.items():
            with self.subTest(name=name):
                self.assertEqual(script_tests(SERVER, {f"scripts/{name}"}), expected)

    def test_the_launcher_selects_every_test_of_its_own(self):
        existing = sorted(path.stem for path in (SERVER / "scripts").glob("test_service_gates*.py"))
        self.assertEqual(existing, SERVICE_GATE_TESTS, "a change of the launcher would not run these")

    def test_affected_modules_select_every_affected_test(self):
        expected = sorted(path.stem for path in (SERVER / "scripts").glob("test_affected*.py"))
        self.assertIn("test_affected_scripts", expected)
        for name in ("affected.py", "affected_scripts.py", "affected_store.py", "affected.sh"):
            with self.subTest(name=name):
                extra = ["test_retire_test_builds"] if name == "affected.sh" else []
                self.assertEqual(script_tests(SERVER, {f"scripts/{name}"}), expected + extra)

    def test_generic_default_and_missing_tests(self):
        with tempfile.TemporaryDirectory() as root:
            scripts = Path(root, "scripts")
            scripts.mkdir()
            for name in ("test_tool.py", "test_hyphen_tool.py"):
                (scripts / name).write_text("")
            self.assertEqual(script_tests(root, {"scripts/tool.py"}), ["test_tool"])
            self.assertEqual(script_tests(root, {"scripts/hyphen-tool"}), ["test_hyphen_tool"])
            self.assertEqual(script_tests(root, {"scripts/untested.py", "scripts/test_gone.py"}), [])
            self.assertEqual(script_tests(root, {"scripts/sub/tool.py", "crates/x/tool.py", "tool.py"}), [])


class ScriptPlanTests(unittest.TestCase):
    def setUp(self):
        self.routes = WorkspaceRoutes(ROOT, PACKAGES)

    def test_script_only_change_selects_no_rust_or_gates(self):
        for mode in ("test", "check"):
            with self.subTest(mode=mode):
                reason, commands, gates = plan(ROOT, {"scripts/disposable_caps.py"}, mode, routes=self.routes)
                self.assertEqual(commands, [unittest_command("test_disposable_caps"),
                                            unittest_command("test_service_gates_caps")])
                self.assertEqual(gates, set())
                self.assertNotIn("Whole workspace", reason)
        reason, commands, gates = plan(ROOT, {"scripts/heavy_job.py"}, "build", routes=self.routes)
        self.assertEqual((commands, gates), ([], set()))

    def test_service_gate_script_selects_no_service_gate(self):
        _reason, commands, gates = plan(ROOT, {"scripts/service-gates-remote.sh"}, "test", routes=self.routes)
        self.assertEqual(commands, [unittest_command(test) for test in
                                    ("test_affected_service_gates", *SERVICE_GATE_TESTS)])
        self.assertEqual(gates, set())

    def test_rust_change_keeps_its_plan_and_adds_script_tests_last(self):
        rust = {"crates/checklist-domain/src/lib.rs"}
        _reason, base, base_gates = plan(ROOT, rust, "check", routes=self.routes)
        _reason, mixed, gates = plan(ROOT, rust | {"scripts/heavy_job.py"}, "check", routes=self.routes)
        self.assertEqual(mixed, base + [unittest_command("test_heavy_job")])
        self.assertEqual(mixed[0], ["./scripts/check-quality.sh", "--source-only"])
        self.assertEqual(gates, base_gates)

    def test_a_changed_difftest_source_or_manifest_checks_the_gate_ownership(self):
        difftest, command = "crates/checklist-difftest", unittest_command("test_affected_store")
        routes = WorkspaceRoutes(SERVER, workspace_packages(SERVER))
        for path, is_checked in (
            (f"{difftest}/tests/pass99.rs", True),
            (f"{difftest}/tests/object_retention/round_files.rs", True),
            (f"{difftest}/Cargo.toml", True),
            ("crates/checklist-store-tickets/Cargo.toml", True),
            ("crates/checklist-store-tickets/src/lib.rs", False),
            (f"{difftest}/fixtures/3A/taxonomy-remap.json", False),
        ):
            with self.subTest(path=path):
                self.assertEqual(command in plan(SERVER, {path}, "check", routes=routes)[1], is_checked)

    def test_emitted_command_runs_from_the_server_folder(self):
        result = subprocess.run(unittest_command("test_affected_web"), cwd=SERVER, capture_output=True,
                                text=True, timeout=120)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("OK", result.stderr)


if __name__ == "__main__":
    unittest.main()
