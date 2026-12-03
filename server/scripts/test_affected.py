from contextlib import redirect_stdout
from io import StringIO
from pathlib import Path
import unittest
from unittest.mock import patch

from affected import PARITY_GATES, SERVICE_GATES, main, plan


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
        ("catalog", "tests/catalog.rs"),
        *((gate, f"tests/{gate}.rs") for gate in sorted(PARITY_GATES)),
        ("media_decisions_terminal", "tests/media_decisions_terminal.rs"),
        ("extra", "tests/extra.rs"),
    ]),
]
DIFF_ROOT = "crates/checklist-difftest"
PARITY_FLAGS = [flag for name in sorted(PARITY_GATES) for flag in ("--test", name)]


class AffectedTests(unittest.TestCase):
    def test_native_and_agent_service_gate_requirements(self):
        database = ("CHECKLIST_TEST_DATABASE_URL",)
        self.assertEqual(SERVICE_GATES["native_cli"], database + (
            "CHECKLIST_5B_SHIM", "CHECKLIST_6A_SCRATCH",
        ))
        self.assertEqual(SERVICE_GATES["native_capture"], database + (
            "CHECKLIST_TEST_S3_ADDR", "CHECKLIST_6D_SCRATCH",
        ))
        for gate in ("native_desktop", "native_handoff", "native_t3", "owner_agents"):
            with self.subTest(gate=gate):
                self.assertEqual(SERVICE_GATES[gate], database)

    def test_service_gate_groups_select_only_requested_targets(self):
        output = StringIO()
        with patch("affected.plan", return_value=("test", [], {"catalog", "parity_workflow", "review"})), \
                patch.dict("os.environ", {"CHECKLIST_SERVICE_GATE": "catalog,parity_workflow"}), \
                patch("sys.argv", ["affected.py", "--all", "--mode", "test", "--service-gates"]), \
                redirect_stdout(output):
            self.assertEqual(main(), 0)
        self.assertEqual(output.getvalue().splitlines(), ["catalog", "parity_workflow"])

    def test_legacy_parity_selector_reaches_the_runner(self):
        output = StringIO()
        with patch("affected.plan", return_value=("test", [], {"parity_media"})), \
                patch.dict("os.environ", {"CHECKLIST_SERVICE_GATE": "parity"}), \
                patch("sys.argv", ["affected.py", "--all", "--service-gates"]), \
                redirect_stdout(output):
            self.assertEqual(main(), 0)
        self.assertEqual(output.getvalue().splitlines(), ["parity"])

    def planned(self, path, mode="test"):
        with patch("affected.workspace_packages", return_value=PACKAGES):
            return plan(ROOT, {path}, mode)[1]

    def test_workspace_inputs_report_the_reason(self):
        for path in ("Cargo.toml", "Cargo.lock", "rust-toolchain.toml", ".cargo/config.toml"):
            with self.subTest(path=path):
                reason, commands, gates = plan(ROOT, {path}, "test")
                self.assertIn(path, reason)
                self.assertEqual(commands, [
                    ["cargo", "build", "--locked", "-p", "checklist-cli", "--bin", "checklist"],
                    ["cargo", "test", "--locked", "--workspace"],
                ])
                self.assertEqual(gates, set(SERVICE_GATES))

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
            ["cargo", "test", "--locked", "-p", "checklist-difftest", "--test", "catalog",
             "--test", "extra", "--test", "identity", "--test", "media_decisions_terminal",
             "--test", "owner_slice", *PARITY_FLAGS, "--test", "server_base",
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
                                 ["catalog", "extra", "identity", "media_decisions_terminal", "owner_slice",
                                  *sorted(PARITY_GATES), "s3_backend",
                                  "server_base", "store_admission"])

    def test_move_export_fixture_selects_just_its_gate_and_prebuilds_the_cli(self):
        packages = [*PACKAGES[:-1], package("checklist-difftest", tests=[
            ("move_export", "tests/move_export.rs"), ("extra", "tests/extra.rs"),
        ])]
        with patch("affected.workspace_packages", return_value=packages):
            _, commands, gates = plan(ROOT, {f"{DIFF_ROOT}/fixtures/7Aa/source.sql"}, "test")
        self.assertEqual(gates, {"move_export"})
        self.assertEqual(commands, [
            ["cargo", "build", "--locked", "-p", "checklist-cli", "--bin", "checklist"],
            ["cargo", "test", "--locked", "-p", "checklist-difftest", "--test", "move_export"],
        ])

    def test_identity_fixture_selects_consuming_gates(self):
        self.assertEqual(self.planned(f"{DIFF_ROOT}/tests/identity/fixtures.rs"), [
            ["cargo", "test", "--locked", "-p", "checklist-difftest",
             "--test", "catalog", "--test", "identity", "--test", "media_decisions_terminal",
             "--test", "owner_slice", *PARITY_FLAGS],
        ])

    def test_shared_parity_fixture_selects_all_parity_targets(self):
        self.assertEqual(self.planned(f"{DIFF_ROOT}/tests/parity/tickets.rs"), [
            ["cargo", "test", "--locked", "-p", "checklist-difftest", *PARITY_FLAGS],
        ])

    def test_terminal_shared_fixture_selects_both_media_targets(self):
        packages = [*PACKAGES[:-1], package("checklist-difftest", tests=[
            ("media_decisions", "tests/media_decisions.rs"),
            ("media_decisions_terminal", "tests/media_decisions_terminal.rs"),
        ])]
        with patch("affected.workspace_packages", return_value=packages):
            _, _, gates = plan(ROOT, {f"{DIFF_ROOT}/tests/media_decisions/round_fixture.rs"}, "test")
        self.assertEqual(gates, {"media_decisions", "media_decisions_terminal"})
        self.assertEqual(SERVICE_GATES["media_decisions_terminal"], SERVICE_GATES["media_decisions"])

    def test_edge_uses_its_named_gate(self):
        self.assertEqual(self.planned("edge/caddy_guard/main.go"), [
            ["cargo", "test", "--locked", "-p", "checklist-difftest", *PARITY_FLAGS,
             "--test", "s3_backend"],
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

    def test_local_assembled_gates_enable_feature_or_report_pending_delegation(self):
        for gate in ("catalog", *sorted(PARITY_GATES)):
            for ready in (False, True):
                with self.subTest(gate=gate, ready=ready):
                    changed = {f"{DIFF_ROOT}/tests/{gate}.rs"}
                    inputs = dict.fromkeys(SERVICE_GATES[gate], "disposable")
                    if not ready:
                        inputs["CHECKLIST_3I_SCRATCH"] = ""
                    output = StringIO()
                    with (patch.dict("os.environ", inputs, clear=True),
                          patch("affected.workspace_packages", return_value=PACKAGES),
                          patch("affected.ROOT", ROOT),
                          patch("affected.git_changed_paths", return_value=changed),
                          patch("affected.subprocess.run") as run,
                          patch("sys.argv", ["affected.py", "--mode", "test", "--run"]),
                          redirect_stdout(output)):
                        self.assertEqual(main(), 0 if ready else 2)
                    expected = ["cargo", "test", "--locked", "-p", "checklist-difftest",
                                "--test", gate]
                    if ready:
                        expected.extend(["--features", "assembled-3i"])
                        self.assertNotIn("delegated", output.getvalue())
                    else:
                        self.assertIn(f"{gate} assembled cases delegated", output.getvalue())
                        self.assertIn("still pending", output.getvalue())
                    self.assertEqual(run.call_args.args, (expected,))


if __name__ == "__main__":
    unittest.main()
