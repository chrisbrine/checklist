from pathlib import Path
from contextlib import nullcontext
import re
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
    def test_ticket_bridge_contract_selects_its_swift_reader(self):
        name = "ChecklistSharedTicketsTests"
        manifest = {"targets": [{"name": name, "type": "test", "dependencies": []}]}
        fixture = "Tests/Shared/ticket-bridge-parity.json"
        self.assertEqual(affected_checks.affected_tests(manifest, {fixture}), [name])

    def test_admin_contract_runs_host_fixture(self):
        name = "ChecklistWorkspaceAdminHostTests"
        manifest = {"targets": [{"name": name, "type": "test", "dependencies": []}]}
        path = "Tests/Shared/workspace-admin-cases.json"
        self.assertEqual(affected_checks.affected_tests(manifest, {path}), [name])

    def test_page_names_run_the_comparison_with_the_app(self):
        name = "ChecklistWorkspacePagesTests"
        manifest = {"targets": [{"name": name, "type": "test", "dependencies": []}]}
        for file in ("page-names", "page-answers"):
            self.assertEqual(affected_checks.affected_tests(manifest, {f"Tests/Shared/{file}.json"}), [name])

    def test_workspace_fixtures_select_their_surface_and_registry(self):
        manifest = {"targets": [
            {"name": f"ChecklistWorkspace{name}Tests", "type": "test", "dependencies": []}
            for name in ("People", "Pages", "Summary", "Settings", "Admin")
        ]}
        for page in ("People", "Summary"):
            fixture = f"Tests/Shared/workspace-{page.lower()}-cases.json"
            self.assertEqual(affected_checks.affected_tests(manifest, {fixture}),
                             ["ChecklistWorkspacePagesTests", f"ChecklistWorkspace{page}Tests"])

    def test_nested_source_owners_and_reverse_dependencies(self):
        checks = affected_checks.affected_tests
        self.assertEqual(checks(MANIFEST, {"Sources/Main/Network/Read.swift"}), ["AppTests", "TransportTests"])
        self.assertEqual(checks(MANIFEST, {"Sources/Main/App.swift"}), ["AppTests"])
        self.assertEqual(checks(MANIFEST, {"Tests/TransportTests/Fixtures/snapshot.json"}), ["TransportTests"])
        self.assertIsNone(checks(MANIFEST, {"Bundle/Info.plist", "Sources/Main/App.swift"}))
        self.assertIsNone(checks(MANIFEST, {"server/crates/checklist-domain/src/lib.rs"}))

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


class WorkspaceBoundaryTests(unittest.TestCase):
    source = Path(__file__).resolve().parents[1] / "Sources"
    module = re.compile(
        r"(?m)^\s*(?:@\w+(?:\([^)]*\))?\s+)*(?:(?:package|public|internal|private|fileprivate)\s+)?"
        r"import\s+(?:(?:class|struct|enum|protocol|func|var|let|typealias)\s+)?(\w+)"
    )

    def test_workspace_imports_stay_within_their_native_or_shared_target(self):
        surfaces = {"Foundation", "SwiftUI", "Observation", "ChecklistSharedWeb"}
        settings = {"Foundation", "SwiftUI", "Observation", "AppKit", "ChecklistStyle", "ChecklistEvidence",
                    "ChecklistWatchCore", "ChecklistTransport", "ChecklistOwner", "ChecklistProjectSettings"}
        admin = surfaces | {"AppKit", "ChecklistOwner", "ChecklistTransport"}
        for name, allowed in (("People", surfaces), ("Summary", surfaces), ("Settings", settings), ("AdminHost", admin)):
            self.check_imports(name, allowed)

    def test_admin_desks_use_the_host_and_their_own_native_services(self):
        common = {"Foundation", "AppKit", "UniformTypeIdentifiers", "ChecklistWorkspaceAdminHost",
                  "ChecklistOwner", "ChecklistTransport"}
        self.check_imports("ProjectAdmin", common | {"ChecklistProjectSettings"})
        self.check_imports("StorageAdmin", common | {"ChecklistPreferences", "ChecklistWatchCore"})
        for name in ("MediaIntake", "MediaLifecycle"):
            self.check_imports(name, common | {"ChecklistMedia"})

    def check_imports(self, name, allowed):
        files = list((self.source / f"ChecklistWorkspace{name}").rglob("*.swift"))
        self.assertTrue(files, name)
        for file in files:
            self.assertFalse(set(self.module.findall(file.read_text())) - allowed, file.name)

    def test_import_scan_includes_qualified_and_selective_imports(self):
        code = "@_exported import WebKit\npackage import struct ChecklistOwner.OwnerIntent"
        self.assertEqual(self.module.findall(code), ["WebKit", "ChecklistOwner"])

    def test_package_layout_has_zero_symlinks_and_zero_exclude_hacks(self):
        root = self.source.parent
        symlinks = [
            p for p in root.rglob("*")
            if ".build" not in p.relative_to(root).parts and p.is_symlink()
        ]
        self.assertEqual(symlinks, [], f"Unexpected symlinks: {symlinks}")
        package_text = (root / "Package.swift").read_text()
        self.assertNotIn("exclude:", package_text)

    def test_shared_test_fixtures_propagate_to_dependent_test_targets(self):
        manifest = {"targets": [
            {"name": "ChecklistTransport", "type": "regular", "dependencies": []},
            {"name": "ChecklistTestFixtures", "type": "regular", "path": "Tests/ChecklistTestFixtures",
             "dependencies": [{"byName": ["ChecklistTransport", None]}]},
            {"name": "ChecklistAgentsTests", "type": "test",
             "dependencies": [{"byName": ["ChecklistTestFixtures", None]}]},
            {"name": "ChecklistListOptionsTests", "type": "test",
             "dependencies": [{"byName": ["ChecklistTestFixtures", None]}]},
            {"name": "ChecklistRichTextTests", "type": "test", "dependencies": []},
        ]}
        self.assertEqual(
            affected_checks.affected_tests(manifest, {"Tests/ChecklistTestFixtures/MockHTTPS.swift"}),
            ["ChecklistAgentsTests", "ChecklistListOptionsTests"],
        )
