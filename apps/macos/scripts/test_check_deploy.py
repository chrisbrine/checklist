import contextlib
import hashlib
import io
import json
import os
from pathlib import Path
import shutil
import sys
import tempfile
import unittest
from unittest.mock import patch

import check_deploy
from test_affected_checks import MANIFEST


SCRIPTS = Path(__file__).resolve().parent
SWIFT_VERSION = "Apple Swift version 6.4.4"
BASE_INPUTS = {
    "Package.swift": "1" * 64,
    "Sources/Main/App.swift": "2" * 64,
    "Sources/Main/Network/Read.swift": "3" * 64,
}


class CheckDeployReceiptTests(unittest.TestCase):
    def setUp(self):
        self.root = Path(tempfile.mkdtemp(prefix="checklist-check-deploy-")).resolve()
        self.addCleanup(self.retire)
        self.receipt_path = self.root / ".local/build/mac-debug-check.json"
        self.binary = self.root / "ChecklistApp"
        self.binary.write_bytes(b"debug-binary-v1")
        self.binary.chmod(0o755)
        self.clean_env = {k: v for k, v in os.environ.items() if not k.startswith("CHECKLIST_")}
        self.clean_env.pop("DEVELOPER_DIR", None)

    def retire(self):
        trash = Path("/workspaces/.trash") if Path("/workspaces/.trash").is_dir() else Path.home() / ".Trash"
        trash.mkdir(exist_ok=True)
        shutil.move(str(self.root), str(trash / self.root.name))

    def product_sha(self):
        return hashlib.sha256(self.binary.read_bytes()).hexdigest()

    def make_receipt(self, *, inputs=None, toolchain=None, product_sha=None,
                     verified=True, test_scope=check_deploy.WHOLE_SUITE, selected_targets=None):
        record = {
            "inputs": dict(BASE_INPUTS if inputs is None else inputs),
            "product_sha256": self.product_sha() if product_sha is None else product_sha,
            "test_scope": test_scope,
            "toolchain": [SWIFT_VERSION, None, sys.version] if toolchain is None else toolchain,
            "verified": verified,
        }
        if selected_targets is not None:
            record["selected_targets"] = list(selected_targets)
        return record

    def write_json_receipt(self, record):
        self.receipt_path.parent.mkdir(parents=True, exist_ok=True)
        raw = (json.dumps(record, sort_keys=True) + "\n").encode("utf-8")
        self.receipt_path.write_bytes(raw)
        return hashlib.sha256(raw).hexdigest()

    def run_check(self, *, check_only, current_inputs=None, swift_version=SWIFT_VERSION,
                  env_extra=None, python_version=None):
        env = dict(self.clean_env)
        if env_extra:
            env.update(env_extra)
        calls = []

        def fake_output(label, *args, lock_fds=()):
            if args[-1] == "--version":
                return swift_version
            if args[-1] == "dump-package":
                return json.dumps(MANIFEST)
            raise AssertionError(f"unexpected output call: {label} {args}")

        def fake_run(label, args, cwd=None, *, lock_fds=()):
            calls.append((label, args))
            if label == "Swift debug product build" and not self.binary.exists():
                self.binary.write_bytes(b"rebuilt-debug-binary")
                self.binary.chmod(0o755)

        stdout = io.StringIO()
        py_ver = sys.version if python_version is None else python_version
        with (patch.object(check_deploy, "ROOT", self.root),
              patch.object(check_deploy, "RECEIPT", self.receipt_path),
              patch.object(check_deploy, "swift_lane", return_value=contextlib.nullcontext()),
              patch.object(check_deploy, "inputs", return_value=dict(BASE_INPUTS if current_inputs is None else current_inputs)),
              patch.object(check_deploy, "product", return_value=self.binary),
              patch.object(check_deploy, "output", side_effect=fake_output),
              patch.object(check_deploy, "run", side_effect=fake_run),
              patch.dict(os.environ, env, clear=True),
              patch.object(sys, "version", py_ver),
              contextlib.redirect_stdout(stdout)):
            check_deploy.check_deploy(check_only=check_only)
        return calls, stdout.getvalue()

    def assert_ran_whole_suite(self, calls):
        labels = [label for label, _ in calls]
        self.assertIn("Swift tests all targets", labels)
        self.assertIn("Python deployment checks", labels)
        swift_args = dict(calls)["Swift tests all targets"]
        self.assertNotIn("--filter", swift_args)

    def test_install_reuses_verified_whole_suite_receipt_and_logs_it(self):
        record = self.make_receipt()
        receipt_sha = self.write_json_receipt(record)
        before_bytes = self.receipt_path.read_bytes()
        self.assertEqual(check_deploy.selected_tests(False, record, BASE_INPUTS, record["toolchain"]), [])

        calls, stdout = self.run_check(check_only=False)

        self.assertEqual(calls, [])
        self.assertIn(f"Reusing verified {check_deploy.WHOLE_SUITE} receipt {self.receipt_path}", stdout)
        self.assertIn(f"receipt SHA-256 {receipt_sha}", stdout)
        self.assertIn(f"product SHA-256 {self.product_sha()}", stdout)
        self.assertEqual(self.receipt_path.read_bytes(), before_bytes)

    def test_check_only_writes_whole_suite_receipt_reused_by_install(self):
        calls, _ = self.run_check(check_only=True)
        self.assert_ran_whole_suite(calls)
        python_args = dict(calls)["Python deployment checks"]
        self.assertIn("test_check_deploy.py", python_args)
        saved = json.loads(self.receipt_path.read_text())
        self.assertEqual(saved["test_scope"], check_deploy.WHOLE_SUITE)
        self.assertNotIn("selected_targets", saved)
        self.assertIs(saved["verified"], True)

        install_calls, install_stdout = self.run_check(check_only=False)
        self.assertEqual(install_calls, [])
        self.assertIn(f"Reusing verified {check_deploy.WHOLE_SUITE} receipt {self.receipt_path}", install_stdout)

    def test_check_only_all_targets_affected_runs_whole_suite_and_install_reuses(self):
        self.write_json_receipt(self.make_receipt())
        updated = {**BASE_INPUTS, "Sources/Main/Network/Read.swift": "9" * 64}

        calls, _ = self.run_check(check_only=True, current_inputs=updated)
        self.assert_ran_whole_suite(calls)
        saved = json.loads(self.receipt_path.read_text())
        self.assertEqual(saved["test_scope"], check_deploy.WHOLE_SUITE)

        install_calls, install_stdout = self.run_check(check_only=False, current_inputs=updated)
        self.assertEqual(install_calls, [])
        self.assertIn(f"Reusing verified {check_deploy.WHOLE_SUITE} receipt {self.receipt_path}", install_stdout)

    def test_install_runs_whole_suite_when_any_input_differs(self):
        variants = {
            "modified": {**BASE_INPUTS, "Sources/Main/App.swift": "a" * 64},
            "added": {**BASE_INPUTS, "Tests/AppTests/New.swift": "b" * 64},
            "removed": {k: v for k, v in BASE_INPUTS.items() if k != "Sources/Main/App.swift"},
        }
        for name, changed_inputs in variants.items():
            with self.subTest(case=name):
                self.write_json_receipt(self.make_receipt())
                calls, stdout = self.run_check(check_only=False, current_inputs=changed_inputs)
                self.assert_ran_whole_suite(calls)
                self.assertIn("deployment inputs differ", stdout)
                saved = json.loads(self.receipt_path.read_text())
                self.assertEqual(saved["inputs"], changed_inputs)
                self.assertEqual(saved["test_scope"], check_deploy.WHOLE_SUITE)

    def test_install_runs_whole_suite_when_toolchain_differs(self):
        cases = [
            ("swift", {"swift_version": "Apple Swift version 6.5.0"}),
            ("developer_dir", {"env_extra": {"DEVELOPER_DIR": "/Applications/Xcode-alt.app/Contents/Developer"}}),
            ("python", {"python_version": "3.99.0 (alt)"}),
        ]
        for name, kwargs in cases:
            with self.subTest(case=name):
                self.write_json_receipt(self.make_receipt())
                calls, stdout = self.run_check(check_only=False, **kwargs)
                self.assert_ran_whole_suite(calls)
                self.assertIn("toolchain differs", stdout)

    def test_install_runs_whole_suite_when_debug_product_differs_or_missing(self):
        with self.subTest(case="different_hash"):
            self.write_json_receipt(self.make_receipt())
            self.binary.write_bytes(b"debug-binary-v2")
            calls, stdout = self.run_check(check_only=False)
            self.assert_ran_whole_suite(calls)
            self.assertIn("debug product SHA-256 differs", stdout)
            self.assertEqual(json.loads(self.receipt_path.read_text())["product_sha256"], self.product_sha())

        with self.subTest(case="missing_binary"):
            self.write_json_receipt(self.make_receipt())
            missing = self.root / "missing-binary-backup"
            self.binary.rename(missing)
            calls, stdout = self.run_check(check_only=False)
            self.assert_ran_whole_suite(calls)
            self.assertIn("debug product missing", stdout)
            self.assertIn("Swift debug product build", [label for label, _ in calls])

    def test_install_runs_whole_suite_when_receipt_missing(self):
        self.assertFalse(self.receipt_path.exists())
        calls, stdout = self.run_check(check_only=False)
        self.assert_ran_whole_suite(calls)
        self.assertIn("receipt missing", stdout)
        self.assertEqual(json.loads(self.receipt_path.read_text())["test_scope"], check_deploy.WHOLE_SUITE)

    def test_install_runs_whole_suite_when_receipt_unverified(self):
        for name, verified in [("false", False), ("string_true", "true"), ("int_one", 1), ("none", None)]:
            with self.subTest(case=name):
                self.write_json_receipt(self.make_receipt(verified=verified))
                calls, stdout = self.run_check(check_only=False)
                self.assert_ran_whole_suite(calls)
                self.assertIn("receipt unverified", stdout)

    def test_install_runs_whole_suite_when_receipt_damaged(self):
        base = self.make_receipt()
        raw_cases = {
            "corrupt_json": b"{not-valid-json",
            "non_utf8": b"\xff\xfe\x00",
            "non_dict": b"[1, 2, 3]\n",
            "duplicate_keys": b'{"verified": true, "verified": true}\n',
            "missing_scope": json.dumps({k: v for k, v in base.items() if k != "test_scope"}).encode(),
            "unknown_scope": json.dumps({**base, "test_scope": "partial"}).encode(),
            "whole_with_targets": json.dumps({**base, "selected_targets": ["AppTests"]}).encode(),
            "affected_no_targets": json.dumps({**base, "test_scope": check_deploy.AFFECTED_TESTS}).encode(),
            "bad_product_sha": json.dumps({**base, "product_sha256": "not-a-sha"}).encode(),
            "empty_inputs": json.dumps({**base, "inputs": {}}).encode(),
        }
        for name, payload in raw_cases.items():
            with self.subTest(case=name):
                self.receipt_path.parent.mkdir(parents=True, exist_ok=True)
                self.receipt_path.write_bytes(payload)
                calls, stdout = self.run_check(check_only=False)
                self.assert_ran_whole_suite(calls)
                self.assertIn("receipt damaged", stdout)

        with self.subTest(case="symlink_receipt"):
            real_target = self.root / "real-receipt.json"
            real_target.write_text(json.dumps(base) + "\n")
            backup = self.root / "old-receipt"
            self.receipt_path.rename(backup)
            self.receipt_path.symlink_to(real_target)
            calls, stdout = self.run_check(check_only=False)
            self.assert_ran_whole_suite(calls)
            self.assertIn("receipt is not a regular file", stdout)
            self.assertFalse(self.receipt_path.is_symlink())

    def test_install_runs_whole_suite_when_checklist_env_present(self):
        for name, extra in [("non_empty", {"CHECKLIST_SECRET": "do-not-print-me"}), ("empty", {"CHECKLIST_FLAG": ""})]:
            with self.subTest(case=name):
                self.write_json_receipt(self.make_receipt())
                before = self.receipt_path.read_bytes()
                calls, stdout = self.run_check(check_only=False, env_extra=extra)
                self.assert_ran_whole_suite(calls)
                self.assertIn("custom CHECKLIST_* environment or private fixture present", stdout)
                self.assertNotIn("do-not-print-me", stdout)
                self.assertEqual(self.receipt_path.read_bytes(), before)

    def test_install_runs_whole_suite_when_private_fixture_present(self):
        fixture = self.root / ".local/server/reports/10A-container-issuers"
        fixture.parent.mkdir(parents=True, exist_ok=True)
        for name, create in [
            ("directory", lambda: fixture.mkdir()),
            ("broken_symlink", lambda: fixture.symlink_to(self.root / "nonexistent-target")),
        ]:
            with self.subTest(case=name):
                self.write_json_receipt(self.make_receipt())
                before = self.receipt_path.read_bytes()
                create()
                calls, stdout = self.run_check(check_only=False)
                self.assert_ran_whole_suite(calls)
                self.assertIn("custom CHECKLIST_* environment or private fixture present", stdout)
                self.assertEqual(self.receipt_path.read_bytes(), before)
                fixture.rename(self.root / f"retired-{name}")

    def test_affected_tests_receipt_reused_by_check_only_but_rejected_by_install(self):
        self.write_json_receipt(self.make_receipt())
        leaf_inputs = {**BASE_INPUTS, "Sources/Main/App.swift": "4" * 64}

        check_calls, _ = self.run_check(check_only=True, current_inputs=leaf_inputs)
        self.assertEqual(check_calls[0][0], "Swift tests AppTests")
        self.assertIn("--filter", check_calls[0][1])
        saved = json.loads(self.receipt_path.read_text())
        self.assertEqual(saved["test_scope"], check_deploy.AFFECTED_TESTS)
        self.assertEqual(saved["selected_targets"], ["AppTests"])

        repeat_calls, repeat_stdout = self.run_check(check_only=True, current_inputs=leaf_inputs)
        self.assertEqual(repeat_calls, [])
        self.assertIn(f"Reusing verified {check_deploy.AFFECTED_TESTS} receipt", repeat_stdout)
        self.assertEqual(json.loads(self.receipt_path.read_text())["test_scope"], check_deploy.AFFECTED_TESTS)

        self.assertIsNone(check_deploy.selected_tests(False, saved, leaf_inputs, saved["toolchain"]))
        install_calls, install_stdout = self.run_check(check_only=False, current_inputs=leaf_inputs)
        self.assert_ran_whole_suite(install_calls)
        self.assertIn("receipt scope affected_tests does not satisfy install", install_stdout)
        upgraded = json.loads(self.receipt_path.read_text())
        self.assertEqual(upgraded["test_scope"], check_deploy.WHOLE_SUITE)
        self.assertNotIn("selected_targets", upgraded)

    def test_install_pipeline_preserves_signing_keychain_rollback_and_source_diff(self):
        remote = (SCRIPTS / "deploy_mac_remote.sh").read_text()
        install = (SCRIPTS / "mac_stage_and_install.sh").read_text()
        stage_src = (SCRIPTS / "stage.py").read_text()
        self.assertIn('"${lane_sync[@]}" diff "$incoming/source" "$repo"', remote)
        self.assertIn("stage.verify_no_keychain_imports", install)
        self.assertIn("codesign --verify --deep --strict", install)
        self.assertIn(".Checklist-previous-", install)
        self.assertIn("retire_old_bundles.py", install)
        self.assertIn('"--options", "runtime"', stage_src)
        self.assertIn("affected_tests", check_deploy.__doc__)
        self.assertIn("whole_suite", check_deploy.__doc__)


if __name__ == "__main__":
    unittest.main()
