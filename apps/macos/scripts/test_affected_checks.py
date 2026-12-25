from pathlib import Path
from contextlib import nullcontext
import unittest
from unittest.mock import patch

import affected_checks
import check_deploy


MANIFEST = {"targets": [
    {"name": "Transport", "type": "regular", "path": "Sources/Main/Network", "dependencies": []},
    {"name": "App", "type": "executable", "path": "Sources/Main", "exclude": ["Network"],
     "dependencies": [{"byName": ["Transport", None]}]},
    {"name": "AppTests", "type": "test", "dependencies": [{"target": ["App", None]}]},
    {"name": "TransportTests", "type": "test", "dependencies": [{"byName": ["Transport", None]}]},
]}


class AffectedChecksTests(unittest.TestCase):
    def test_nested_source_owners_and_reverse_dependencies(self):
        checks = affected_checks.affected_tests
        self.assertEqual(checks(MANIFEST, {"Sources/Main/Network/Read.swift"}), ["AppTests", "TransportTests"])
        self.assertEqual(checks(MANIFEST, {"Sources/Main/App.swift"}), ["AppTests"])
        self.assertEqual(checks(MANIFEST, {"Tests/TransportTests/Fixtures/snapshot.json"}), ["TransportTests"])
        self.assertIsNone(checks(MANIFEST, {"Bundle/Info.plist", "Sources/Main/App.swift"}))
        self.assertIsNone(checks(MANIFEST, {"server/crates/checklist-difftest/src/move_verify/evidence.py"}))

    def test_noop_manifest_and_full_release(self):
        select = check_deploy.selected_tests
        recorded = {
            "toolchain": "swift",
            "inputs": {"Package.swift": "old"},
            "product_sha256": "0" * 64,
            "test_scope": check_deploy.WHOLE_SUITE,
            "verified": True,
        }
        self.assertEqual(select(True, recorded, recorded["inputs"], "swift"), [])
        self.assertEqual(select(False, recorded, recorded["inputs"], "swift"), [])
        self.assertIsNone(select(True, recorded, {"Package.swift": "new"}, "swift"))
        self.assertIsNone(select(True, recorded, recorded["inputs"], "new swift"))
        affected = {**recorded, "test_scope": check_deploy.AFFECTED_TESTS, "selected_targets": ["AppTests"]}
        self.assertEqual(select(True, affected, affected["inputs"], "swift"), [])
        self.assertIsNone(select(False, affected, affected["inputs"], "swift"))
        legacy = {k: v for k, v in recorded.items() if k != "test_scope"}
        self.assertIsNone(select(False, legacy, legacy["inputs"], "swift"))
        failed = {**recorded, "verified": False}
        self.assertIsNone(select(True, failed, {**failed["inputs"], "Sources/Main/App.swift": "new"}, "swift"))

    def test_changed_product_from_test_invocation_covers_debug_link(self):
        binary = Path("ChecklistApp")
        with (patch.object(check_deploy, "artifact_stamp", side_effect=[None, (1,)]),
              patch.object(check_deploy, "run") as run, patch("builtins.print") as message):
            check_deploy.swift_checks(binary, ["AppTests"])
        run.assert_called_once_with("Swift tests AppTests", check_deploy.test_command(["AppTests"]), lock_fds=())
        message.assert_called_once_with("Swift tests linked ChecklistApp", flush=True)
        self.assertEqual(run.call_args.args[1][-1], r"^(AppTests)\.")

    def test_unchanged_product_requires_explicit_build(self):
        binary = Path("ChecklistApp")
        with (patch.object(check_deploy, "artifact_stamp", return_value=(1,)),
              patch.object(check_deploy, "run") as run):
            check_deploy.swift_checks(binary, ["TransportTests"])
        self.assertEqual(run.call_count, 2)
        self.assertEqual(run.call_args.args[1][-2:], ["--product", "ChecklistApp"])

    def test_failed_forced_check_supersedes_previous_receipt(self):
        previous = {"inputs": {"Package.swift": "same"}, "verified": True}
        loaded = check_deploy.LoadedReceipt(previous, "a" * 64, None)
        with (patch.object(check_deploy, "swift_lane", return_value=nullcontext()),
              patch.object(check_deploy, "inputs", return_value=previous["inputs"]),
              patch.object(check_deploy, "default_test_inputs", return_value=True),
              patch.object(check_deploy, "output", return_value="swift"),
              patch.object(check_deploy, "load_receipt", return_value=loaded),
              patch.object(check_deploy, "product", return_value=Path("ChecklistApp")),
              patch.object(check_deploy, "swift_checks", side_effect=RuntimeError("failing check")),
              patch.object(check_deploy, "write_receipt") as save,
              self.assertRaisesRegex(RuntimeError, "failing check")):
            check_deploy.check_deploy(check_only=False)
        save.assert_called_once_with({"inputs": previous["inputs"], "verified": False})
