from pathlib import Path
import unittest
from unittest.mock import patch

from affected import plan


ROOT = Path("/server")


def package(name, dependencies=(), tests=()):
    return {
        "name": name,
        "manifest_path": str(ROOT / "crates" / name / "Cargo.toml"),
        "dependencies": [{"path": str(ROOT / "crates" / dep)} for dep in dependencies],
        "targets": [
            {"name": test, "kind": ["test"], "src_path": str(ROOT / "crates" / name / path)}
            for test, path in tests
        ],
    }


PACKAGES = [
    package("checklist-domain"),
    package("checklist-store", ["checklist-domain"]),
    package("checklist-server", ["checklist-store"]),
    package("checklist-objects"),
    package("checklist-difftest", ["checklist-server"], [
        ("server_base", "tests/server_base.rs"),
        ("store_admission", "tests/store_admission/main.rs"),
        ("s3_backend", "tests/s3_backend.rs"),
        ("identity", "tests/identity.rs"),
        ("owner_slice", "tests/owner_slice.rs"),
        ("extra", "tests/extra.rs"),
    ]),
]
DIFF_ROOT = "crates/checklist-difftest"


class AffectedTests(unittest.TestCase):
    def planned(self, path, mode="test"):
        with patch("affected.workspace_packages", return_value=PACKAGES):
            return plan(ROOT, {path}, mode)[1]

    def test_workspace_inputs_report_the_reason(self):
        for path in ("Cargo.toml", "Cargo.lock", "rust-toolchain.toml", ".cargo/config.toml"):
            with self.subTest(path=path):
                reason, commands, gates = plan(ROOT, {path}, "test")
                self.assertIn(path, reason)
                self.assertEqual(commands, [["cargo", "test", "--locked", "--workspace"]])
                self.assertEqual(gates, {"identity", "owner_slice", "s3_backend", "store_admission"})

    def test_docs_only_skips_cargo_metadata(self):
        with patch("affected.workspace_packages") as metadata:
            _, commands, gates = plan(ROOT, {"docs/server.md", "crates/checklist-store/README.md"}, "check")
            self.assertEqual(commands, [])
            self.assertEqual(gates, set())
            metadata.assert_not_called()

    def test_selected_service_gates_exclude_other_test_targets(self):
        with patch("affected.workspace_packages", return_value=PACKAGES):
            _, _, gates = plan(ROOT, {f"{DIFF_ROOT}/tests/{name}.rs"
                                      for name in ("extra", "identity")}, "test")
        self.assertEqual(gates, {"identity"})

    def test_reverse_dependents_and_gate_ownership(self):
        commands = self.planned("crates/checklist-domain/src/lib.rs")
        self.assertEqual(commands, [
            ["cargo", "test", "--locked", "-p", "checklist-domain", "-p", "checklist-server",
             "-p", "checklist-store"],
            ["cargo", "test", "--locked", "-p", "checklist-difftest", "--test", "extra",
             "--test", "identity", "--test", "owner_slice", "--test", "server_base",
             "--test", "store_admission"],
        ])

    def test_test_edits_are_linted_and_run_as_named_targets(self):
        for path in ("tests/store_admission/main.rs", "tests/store_admission/helper.rs",
                     "tests/store_admission/input.md"):
            with self.subTest(path=path):
                commands = self.planned(f"{DIFF_ROOT}/{path}", "check")
                flags = ["--locked", "-p", "checklist-difftest", "--test", "store_admission"]
                self.assertEqual(commands, [
                    ["cargo", "clippy", *flags, "--", "-D", "warnings"],
                    ["cargo", "test", *flags],
                ])

    def test_shared_differential_paths_select_every_gate(self):
        for path in ("src/lib.rs", "tests/common/mod.rs", "tests/common/input.md",
                     "fixtures/schema.json", "fixtures/input.md"):
            with self.subTest(path=path):
                [command] = self.planned(f"{DIFF_ROOT}/{path}")
                self.assertEqual(command[command.index("--test") + 1::2],
                                 ["extra", "identity", "owner_slice", "s3_backend",
                                  "server_base", "store_admission"])

    def test_identity_fixture_selects_both_consuming_gates(self):
        self.assertEqual(self.planned(f"{DIFF_ROOT}/tests/identity/fixtures.rs"), [
            ["cargo", "test", "--locked", "-p", "checklist-difftest",
             "--test", "identity", "--test", "owner_slice"],
        ])

    def test_edge_uses_its_named_gate(self):
        self.assertEqual(self.planned("edge/caddy_guard/main.go"), [
            ["cargo", "test", "--locked", "-p", "checklist-difftest", "--test", "s3_backend"],
        ])

    def test_build_compiles_gate_without_running_it(self):
        self.assertEqual(self.planned(f"{DIFF_ROOT}/tests/server_base/input.md", "build"), [
            ["cargo", "test", "--locked", "-p", "checklist-difftest",
             "--test", "server_base", "--no-run"],
        ])

    def test_production_build_skips_differential_gates(self):
        self.assertEqual(self.planned("crates/checklist-store/src/lib.rs", "build"), [
            ["cargo", "build", "--locked", "-p", "checklist-server", "-p", "checklist-store"],
        ])

    def test_build_includes_an_edited_differential_library(self):
        self.assertEqual(self.planned(f"{DIFF_ROOT}/src/lib.rs", "build"), [
            ["cargo", "build", "--locked", "-p", "checklist-difftest"],
        ])


if __name__ == "__main__":
    unittest.main()
