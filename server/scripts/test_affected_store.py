"""Tightened store-area routing and soundness tests for affected.py."""

import re
import unittest
from unittest.mock import patch

import affected
from affected import GATE_PACKAGES, WorkspaceRoutes, plan
from affected_store import STORE_FACADE, reverse_dependents
from test_affected import FIXTURE_TARGETS, PACKAGES, ROOT, package


STORE_AREA_CASES = (
    (
        "checklist-store-tickets",
        {"projects", "triages", "review", "authority", "ticket_context_parity", "catalog"},
        {"store_admission", "server_base", "backup_records", "s3_backend", "deployed_edge", "mac_supervisor"},
        "checklist-store-backup-records",
    ),
    (
        "checklist-store-triage",
        {"triages", "review", "authority", "parity_workflow", "catalog"},
        {"store_admission", "server_base", "backup_records", "identity", "object_lifecycle"},
        "checklist-store-backup-records",
    ),
    (
        "checklist-store-communication",
        {"communication", "activity", "parity_communication", "catalog"},
        {"server_base", "identity", "object_lifecycle", "s3_backend", "storage_catalog_settlement", "deployed_edge"},
        "checklist-store-backup-records",
    ),
    (
        "checklist-store-review",
        {"review", "review_prepare_parity", "authority", "parity_workflow", "catalog"},
        {"store_admission", "server_base", "backup_records", "triages", "identity", "object_lifecycle"},
        "checklist-store-tickets",
    ),
    (
        "checklist-store-media-authoring",
        {"media_authoring", "media_intake", "media_decisions", "owner_inbox", "parity_media", "catalog"},
        {"store_admission", "server_base", "identity", "object_lifecycle", "s3_backend", "storage_catalog_settlement"},
        "checklist-store-tickets",
    ),
    (
        "checklist-store-backup-records",
        {"backup_records", "backup_attention_parity", "storage_incomplete_retirement",
         "object_retention", "store_admission", "parity_storage", "catalog"},
        {"projects", "triages", "review", "media_authoring", "communication", "identity"},
        "checklist-store-tickets",
    ),
)


class AffectedStoreTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.real_root = affected.ROOT
        cls.packages = affected.workspace_packages(cls.real_root)
        cls.routes = WorkspaceRoutes(cls.real_root, cls.packages)
        cls.crate_dirs = {
            name: folder.relative_to(cls.real_root).as_posix()
            for folder, name in cls.routes.roots.items()
        }

    def test_store_area_edits_select_only_genuine_dependents_and_mapped_gates(self):
        for crate, required_gates, excluded_gates, unrelated_crate in STORE_AREA_CASES:
            path = f"crates/{crate}/src/lib.rs"
            expected_pkgs = reverse_dependents({crate}, self.routes.dependencies) - {"checklist-difftest"}
            with self.subTest(crate=crate):
                build_pkgs, _, build_gates = self.routes.for_path(path, build_only=True)
                test_pkgs, _, test_gates = self.routes.for_path(path, build_only=False)
                self.assertEqual(build_pkgs, expected_pkgs)
                self.assertEqual(test_pkgs, expected_pkgs)
                self.assertEqual(build_gates, set())
                self.assertNotIn(unrelated_crate, test_pkgs)
                self.assertLessEqual(required_gates, test_gates)
                self.assertEqual(excluded_gates & test_gates, set())

    def test_untracked_and_mixed_store_files_keep_exact_cargo_closure(self):
        for crate, *_ in STORE_AREA_CASES:
            existing = f"crates/{crate}/src/lib.rs"
            untracked = f"crates/{crate}/src/new_untracked_module.rs"
            with self.subTest(crate=crate):
                for mode in ("build", "test"):
                    focused = plan(self.real_root, {existing}, mode, routes=self.routes)[1]
                    self.assertEqual(plan(self.real_root, {untracked}, mode, routes=self.routes)[1], focused)
                    self.assertEqual(plan(self.real_root, {existing, untracked}, mode, routes=self.routes)[1], focused)

    def test_every_difftest_target_is_mapped_and_direct_imports_are_sound(self):
        self.assertEqual(set(self.routes.targets) - set(GATE_PACKAGES), set())
        crate_re = re.compile(r"\b(checklist_[a-z0-9_]+)\b")
        for target in sorted(self.routes.targets):
            for crate in sorted(self._target_imports(target, crate_re)):
                _, _, gates = self.routes.for_path(f"{self.crate_dirs[crate]}/src/lib.rs", build_only=False)
                self.assertIn(target, gates, f"{crate} imported by {target} must select {target}")
        for crate in sorted(self.routes.dependencies):
            if crate.startswith("checklist-store-"):
                _, _, gates = self.routes.for_path(f"{self.crate_dirs[crate]}/src/lib.rs", build_only=False)
                self.assertTrue(gates, f"{crate} must select at least one difftest gate")

    def _target_imports(self, target, crate_re):
        files = []
        entry = self.real_root / f"crates/checklist-difftest/tests/{target}.rs"
        if entry.is_file():
            files.append(entry)
        folder = self.real_root / f"crates/checklist-difftest/tests/{target}"
        if folder.is_dir():
            files.extend(folder.rglob("*.rs"))
        return {
            match.replace("_", "-")
            for file in files
            for match in crate_re.findall(file.read_text(encoding="utf-8", errors="ignore"))
            if match.replace("_", "-") in self.routes.dependencies
        }

    def test_unmapped_store_crate_and_unmapped_target_fail_safe(self):
        packages = [
            package("checklist-store-new-area"),
            package("checklist-store-runtime", ["checklist-store-new-area"]),
            package("checklist-difftest", ["checklist-store-runtime"], [
                ("store_admission", "tests/store_admission.rs"),
                ("brand_new_gate", "tests/brand_new_gate.rs"),
            ]),
        ]
        routes = WorkspaceRoutes(ROOT, packages)
        pkgs, _, gates = routes.for_path("crates/checklist-store-new-area/src/lib.rs", build_only=False)
        self.assertEqual(pkgs, {"checklist-store-new-area", "checklist-store-runtime"})
        self.assertEqual(gates, {"store_admission", "brand_new_gate"})

    def test_deleted_store_fixtures_route_through_store_core(self):
        packages = [
            p for p in PACKAGES[:-1] if p["name"] not in {STORE_FACADE, "checklist-server"}
        ] + [
            package("checklist-api", ["checklist-store-runtime"]),
            package("checklist-api-registry", ["checklist-api"]),
            package("checklist-server", ["checklist-api-registry"]),
            package("checklist-difftest", ["checklist-server"], tests=[
                (target, f"tests/{target}.rs") for target in sorted(FIXTURE_TARGETS)
            ]),
        ]
        prior_targets = FIXTURE_TARGETS - {"client_protocol", "move_export", "s3_backend"}
        for filename in (
            "migrations/020000_baseline.sql", "migrations/020100_identity.sql",
            "migrations/030100_projects.sql", "migrations/040100_object_lifecycle.sql",
            "migrations/040200_object_retention.sql", "src/agents/received_page.sql",
            "src/agents/roster.sql", "src/identity/source_archives.rs",
        ):
            path = f"crates/checklist-store/{filename}"
            with self.subTest(path=path), patch("affected.workspace_packages", return_value=packages):
                _, test_cmds, _ = plan(ROOT, {path}, "test")
                self.assertEqual({t for c in test_cmds for f, t in zip(c, c[1:]) if f == "--test"}, prior_targets)
                _, build_cmds, _ = plan(ROOT, {path}, "build")
                self.assertEqual({t for c in build_cmds for f, t in zip(c, c[1:]) if f == "--test"}, set())
                self.assertIn("checklist-api", build_cmds[0][4::2])


if __name__ == "__main__":
    unittest.main()
