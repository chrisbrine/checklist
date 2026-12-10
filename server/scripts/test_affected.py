from contextlib import redirect_stdout
from io import StringIO
from pathlib import Path
from subprocess import CalledProcessError
import tempfile
import unittest
from unittest.mock import patch

from affected import (
    GATE_PATHS, PARITY_GATES, SERVICE_GATES, STORE_BASELINE_PREFIX, STORE_LEDGER, WorkspaceRoutes,
    git_changed_paths, main, plan,
)


ROOT = Path("/server")


def package(name, dependencies=(), tests=(), *, root=ROOT):
    return {
        "name": name,
        "manifest_path": str(root / "crates" / name / "Cargo.toml"),
        "dependencies": [{"path": str(root / "crates" / dep)} for dep in dependencies],
        "targets": [
            {"name": test, "kind": ["test"], "src_path": str(root / "crates" / name / path)}
            for test, path in tests
        ],
    }


PACKAGES = [
    package("checklist-domain"),
    package("checklist-store-core", ["checklist-domain"]),
    package("checklist-store-runtime", ["checklist-store-core"]),
    package("checklist-store", ["checklist-store-runtime"]),
    package("checklist-server", ["checklist-store"]),
    package("checklist-transfer-edge"),
    package("checklist-objects", ["checklist-transfer-edge"]),
    package("checklist-difftest", ["checklist-server"], [
        ("server_base", "tests/server_base.rs"),
        ("store_admission", "tests/store_admission/main.rs"),
        ("s3_backend", "tests/s3_backend.rs"),
        ("object_lifecycle", "tests/object_lifecycle.rs"),
        ("retention_records", "tests/retention_records.rs"),
        ("harness", "tests/harness.rs"),
        ("identity", "tests/identity.rs"),
        ("owner_slice", "tests/owner_slice.rs"),
        ("catalog", "tests/catalog.rs"),
        *((gate, f"tests/{gate}.rs") for gate in sorted(PARITY_GATES)),
        ("media_decisions_terminal", "tests/media_decisions_terminal.rs"),
        ("extra", "tests/extra.rs"),
    ]),
]
DIFF_ROOT = "crates/checklist-difftest"
FIXTURE_TARGETS = set(SERVICE_GATES) | {"harness"}
PARITY_FLAGS = [flag for name in sorted(PARITY_GATES) for flag in ("--test", name)]
CLIENT_FIXTURE_BUILD = [
    "cargo", "build", "--locked", "-p", "checklist-cli", "-p", "checklist-cli-host",
    "--bin", "checklist", "--example", "checklist-stdio-fixture",
]


class AffectedTests(unittest.TestCase):
    def test_check_plans_start_with_the_full_quality_audit(self):
        audit = ["./scripts/check-quality.sh", "--source-only"]
        for paths, all_requested in (
            ({"crates/checklist-domain/src/lib.rs"}, False),
            ({f"{DIFF_ROOT}/tests/store_admission/main.rs"}, False),
            ({f"{DIFF_ROOT}/src/lib.rs"}, False),
            ({"Cargo.toml"}, False),
            (set(), True),
        ):
            with self.subTest(paths=paths, all_requested=all_requested):
                with patch("affected.workspace_packages", return_value=PACKAGES):
                    _, commands, _ = plan(ROOT, paths, "check", all_requested)
                self.assertEqual(commands[0], audit)
                self.assertEqual(commands.count(audit), 1)

    def test_check_run_stops_when_the_quality_audit_fails(self):
        audit = ["./scripts/check-quality.sh", "--source-only"]
        paths = {f"{DIFF_ROOT}/tests/store_admission/main.rs"}
        output = StringIO()
        with patch("affected.ROOT", ROOT), patch("affected.git_changed_paths", return_value=paths), \
                patch("affected.workspace_packages", return_value=PACKAGES), \
                patch("affected.subprocess.run", side_effect=CalledProcessError(1, audit)) as run, \
                patch("sys.argv", ["affected.py", "--run"]), redirect_stdout(output):
            self.assertEqual(main(), 1)
        run.assert_called_once()
        self.assertEqual(run.call_args.args, (audit,))
        self.assertIn(" ".join(audit), output.getvalue().splitlines())

    def test_build_and_test_modes_keep_their_selected_cargo_operations(self):
        for mode in ("build", "test"):
            with self.subTest(mode=mode):
                commands = self.planned("crates/checklist-objects/src/lib.rs", mode)
                self.assertTrue(commands)
                self.assertTrue(all(command[0] == "cargo" for command in commands))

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

    def fixture_plan(self, path, mode="test"):
        packages = [
            *PACKAGES[:-1], package("checklist-api"), package("checklist-api-registry"),
            package("checklist-cli-native", ["checklist-client"]), package("checklist-client"),
            package("checklist-difftest", ["checklist-client"], tests=[
                (target, f"tests/{target}.rs") for target in sorted(FIXTURE_TARGETS)
            ]),
        ]
        with patch("affected.workspace_packages", return_value=packages):
            _, commands, _ = plan(ROOT, {path}, mode)
        return commands

    def fixture_targets(self, path, mode="test"):
        commands = self.fixture_plan(path, mode)
        return {target for command in commands
                for flag, target in zip(command, command[1:]) if flag == "--test"}

    def test_workspace_inputs_report_the_reason(self):
        for path in ("Cargo.toml", "Cargo.lock", "rust-toolchain", "rust-toolchain.toml",
                     ".cargo/config", ".cargo/config.toml"):
            with self.subTest(path=path):
                reason, commands, gates = plan(ROOT, {path}, "test")
                self.assertIn(path, reason)
                self.assertEqual(commands, [
                    CLIENT_FIXTURE_BUILD,
                    ["cargo", "test", "--locked", "--workspace"],
                ])
                self.assertEqual(gates, set(SERVICE_GATES))

    def test_departed_member_manifest_selects_workspace_and_keeps_named_inputs(self):
        paths = {"crates/departed/Cargo.toml", f"{DIFF_ROOT}/tests/server_base.rs"}
        routes = WorkspaceRoutes(ROOT, PACKAGES)
        reason, commands, gates = plan(ROOT, paths, "build", routes=routes)
        self.assertIn("crates/departed/Cargo.toml", reason)
        self.assertIn(["cargo", "build", "--locked", "--workspace"], commands)
        self.assertIn(["cargo", "test", "--locked", "-p", "checklist-difftest",
                       "--test", "server_base", "--no-run"], commands)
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
             "-p", "checklist-store", "-p", "checklist-store-core", "-p", "checklist-store-runtime"],
            ["cargo", "test", "--locked", "-p", "checklist-difftest", "--test", "catalog",
             "--test", "extra", "--test", "harness", "--test", "identity", "--test", "media_decisions_terminal",
             "--test", "object_lifecycle", "--test", "owner_slice", *PARITY_FLAGS,
             "--test", "retention_records", "--test", "server_base",
             "--test", "store_admission"],
        ])

    def test_target_gated_package_dependencies_keep_consumers_on_any_host(self):
        for kind in (None, "dev", "build"):
            for system in ("linux", "macos", "windows"):
                with self.subTest(kind=kind, platform=system):
                    self.assert_target_dependency(kind, system)

    def assert_target_dependency(self, kind, system):
        split = package("split")
        desktop = package("parent", ["split"])
        diff = package("checklist-difftest", ["parent"], [("catalog", "tests/catalog.rs")])
        for consumer in (desktop, diff):
            consumer["dependencies"][0].update(
                target=f'cfg(target_os = "{system}")', kind=kind, rename="aliased",
            )
        routes = WorkspaceRoutes(ROOT, [split, desktop, diff])
        for mode in ("build", "test", "check"):
            _, commands, gates = plan(ROOT, {"crates/split/src/lib.rs"}, mode, routes=routes)
            self.assertEqual(gates, {"catalog"})
            self.assertTrue(any("parent" in command and "split" in command for command in commands))
            self.assertTrue(any("catalog" in command and "--test" in command for command in commands))

    def test_split_components_keep_parent_and_differential_consumers(self):
        for split, parent, gate in (
            ("checklist-api-identity", "checklist-api", "identity"),
            ("checklist-cli-native-codex", "checklist-cli-native", "native_desktop"),
            ("checklist-store-project-access", "checklist-store-runtime", "store_admission"),
            ("checklist-quality-compiler", "checklist-quality", None),
        ):
            with self.subTest(split=split):
                packages = [package(split), package(parent, [split])]
                if gate:
                    packages.append(package("checklist-difftest", [parent], [(gate, f"tests/{gate}.rs")]))
                routes = WorkspaceRoutes(ROOT, packages)
                affected, _, gates = routes.for_path(f"crates/{split}/src/lib.rs", build_only=False)
                self.assertEqual(affected, {split, parent})
                if gate:
                    self.assertIn(gate, gates)

    def test_included_paths_select_named_targets_in_each_mode(self):
        with tempfile.TemporaryDirectory() as checkout:
            root = Path(checkout) / "server"
            entries = {
                f"{DIFF_ROOT}/tests/alpha.rs": 'mod bridge;\n#[path = "shared.rs"] mod shared;',
                f"{DIFF_ROOT}/tests/bridge/mod.rs":
                    '#[cfg_attr(target_os = "linux", path = "../beta/owned.rs")] mod elsewhere;',
                f"{DIFF_ROOT}/tests/gamma.rs": '#[path = "shared.rs"] mod shared;',
                f"{DIFF_ROOT}/tests/shared.rs": 'include!("../../../../deploy/test_template.rs");',
            }
            for filename, content in entries.items():
                path = root / filename
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(content)
            tests = [(name, f"tests/{name}.rs") for name in ("alpha", "beta", "gamma")]
            routes = WorkspaceRoutes(root, [package("checklist-difftest", tests=tests, root=root)])
            for mode in ("build", "test", "check"):
                for path, expected in (
                    (f"{DIFF_ROOT}/tests/beta/owned.rs", {"alpha", "beta"}),
                    ("deploy/test_template.rs", {"alpha", "gamma"}),
                ):
                    with self.subTest(path=path, mode=mode):
                        _, commands, _ = plan(root, {path}, mode, routes=routes)
                        cargo_commands = [command for command in commands if command[0] == "cargo"]
                        for command in cargo_commands:
                            targets = {value for flag, value in zip(command, command[1:]) if flag == "--test"}
                            self.assertEqual(targets, expected)
                        self.assertTrue(cargo_commands)

    def test_git_diff_collects_tracked_and_untracked_external_inputs(self):
        with patch("affected.subprocess.check_output", side_effect=(
            b"base\n", b"server/Cargo.toml\0deploy/tracked.rs\0", b"deploy/untracked.rs\0",
        )) as git:
            self.assertEqual(git_changed_paths(ROOT, "HEAD"), {
                "Cargo.toml", "deploy/tracked.rs", "deploy/untracked.rs",
            })
        self.assertEqual([call.args[0][-1] for call in git.call_args_list[1:]], ["--", "--"])

    def test_full_ledger_and_sqlx_route_to_core_and_full_ledger_consumers(self):
        for path in (f"{STORE_LEDGER}/060401_agents_pages_roster_triggers.sql", ".sqlx/query-example.json"):
            with self.subTest(path=path):
                self.assert_full_ledger_route(path)

    def assert_full_ledger_route(self, path):
        packages, _, gates = WorkspaceRoutes(ROOT, PACKAGES).for_path(path, build_only=False)
        self.assertEqual(packages, {
            "checklist-store-core", "checklist-store-runtime", "checklist-store", "checklist-server",
        })
        self.assertTrue({"retention_records", "server_base", "store_admission"} <= gates)
        self.assertNotIn("s3_backend", gates)

    def test_raw_sql_routes_to_its_exact_compiling_consumers(self):
        shared_migrations = (*STORE_BASELINE_PREFIX, f"{STORE_LEDGER}/020100_identity.sql",
                             f"{STORE_LEDGER}/040100_object_lifecycle.sql")
        edge_only = (f"{STORE_LEDGER}/030100_projects.sql", f"{STORE_LEDGER}/040200_object_retention.sql")
        for path in (*shared_migrations, *edge_only):
            with self.subTest(path=path):
                packages, _, gates = WorkspaceRoutes(ROOT, PACKAGES).for_path(path, build_only=True)
                self.assertIn("checklist-transfer-edge", packages)
                self.assertIn("checklist-store-core", packages)
                allowed = {"s3_backend", "object_lifecycle"} if path in shared_migrations else {"s3_backend"}
                self.assertEqual(gates, allowed)

    def test_transfer_area_keeps_its_reference_store_consumers(self):
        packages, _, gates = WorkspaceRoutes(ROOT, PACKAGES).for_path(
            "crates/checklist-transfer-edge/src/lib.rs", build_only=False,
        )
        self.assertEqual(packages, {
            "checklist-transfer-edge", "checklist-objects", "checklist-store", "checklist-server",
        })
        self.assertEqual(gates, {
            "catalog", "extra", "harness", "identity", "media_decisions_terminal",
            "object_lifecycle", "owner_slice", "retention_records", "s3_backend",
            "server_base", "store_admission", *PARITY_GATES,
        })

    def test_retired_facade_ledger_path_does_not_route_as_a_live_sql_consumer(self):
        _, _, gates = WorkspaceRoutes(ROOT, PACKAGES).for_path(
            "crates/checklist-store/migrations/020000_baseline.sql", build_only=True,
        )
        self.assertEqual(gates, set())

    def test_facade_change_keeps_reserved_assembly_and_server_routes(self):
        _, _, gates = WorkspaceRoutes(ROOT, PACKAGES).for_path(
            "crates/checklist-store/src/lib.rs", build_only=False,
        )
        self.assertEqual(gates, {
            "catalog", "extra", "harness", "identity", "media_decisions_terminal", "object_lifecycle",
            "owner_slice", "retention_records", "server_base", "store_admission", *PARITY_GATES,
        })

    def test_shared_fixtures_keep_the_prior_targets(self):
        server = Path(__file__).resolve().parent.parent
        fixtures = server / DIFF_ROOT / "fixtures"
        paths = [file for pattern in ("3*/**/*", "4A/**/*")
                 for file in fixtures.glob(pattern) if file.is_file()]
        self.assertTrue(paths)
        for file in paths:
            path = file.relative_to(server).as_posix()
            with self.subTest(path=path):
                self.assertEqual(self.fixture_targets(path), FIXTURE_TARGETS)
                self.assertEqual(self.fixture_targets(path, "build"), FIXTURE_TARGETS)

    def test_chart_numbers_declares_both_communication_consumers(self):
        path = f"{DIFF_ROOT}/fixtures/3E/chart-numbers.json"
        consumers = {"communication", "parity_communication"}
        self.assertTrue(consumers <= self.fixture_targets(path))
        for consumer in consumers:
            with self.subTest(consumer=consumer):
                self.assertIn(path, GATE_PATHS[consumer])

    def test_transfer_qualification_routes_to_its_three_fixture_consumers(self):
        directory = "crates/checklist-transfer-edge/src/transfer_edge/qualification"
        expected = {"native_capture", "object_retention", "s3_backend"}
        path = f"{directory}/cases/exact.rs"
        broad = FIXTURE_TARGETS - {"client_protocol", "move_export"}
        self.assertEqual(self.fixture_targets(path), broad)
        with patch.object(Path, "is_file", autospec=True, side_effect=lambda file: file == ROOT / path):
            self.assertEqual(self.fixture_targets(path, "build"), expected)
            self.assertEqual(self.fixture_targets(path), expected)
            compiled, _ = self.fixture_plan(path, "build")
        self.assertEqual(compiled, ["cargo", "test", "--locked", "-p", "checklist-transfer-edge", "--lib", "--no-run"])
        self.assertEqual(self.fixture_targets(f"{directory}/mod.rs"), broad)

    def test_native_and_client_fixtures_keep_the_prior_targets(self):
        prior_routes = {
            "crates/checklist-cli-native/src/providers/tests/t3/fixture.sh": {"native_handoff", *PARITY_GATES},
            "crates/checklist-cli-native/src/providers/tests/t3/mod.rs": {"native_handoff", *PARITY_GATES},
            "crates/checklist-cli-native/src/providers/claude_desktop/peer.rs": {
                "native_handoff", "native_t3", *PARITY_GATES,
            },
            "crates/checklist-client/src/mcp/channel/source_upload/archive.fixture": {
                "harness", "native_handoff", "native_t3",
            },
        }
        for path, targets in prior_routes.items():
            with self.subTest(path=path):
                self.assertTrue(targets <= self.fixture_targets(path))

    def test_native_assembly_fixture_scripts_keep_the_prior_targets(self):
        for name in ("run_service_cases.py", "swift_reference.py"):
            path = f"{DIFF_ROOT}/tests/assembly/{name}"
            with self.subTest(path=path):
                self.assertTrue({"native_capture", "native_cli"} <= self.fixture_targets(path, "build"))

    def test_deleted_store_fixtures_keep_the_prior_test_targets(self):
        prior_targets = FIXTURE_TARGETS - {"client_protocol", "move_export", "s3_backend"}
        for filename in (
            "migrations/020000_baseline.sql", "migrations/020100_identity.sql",
            "migrations/030100_projects.sql", "migrations/040100_object_lifecycle.sql",
            "migrations/040200_object_retention.sql", "src/agents/received_page.sql",
            "src/agents/roster.sql", "src/identity/source_archives.rs",
        ):
            path = f"crates/checklist-store/{filename}"
            with self.subTest(path=path):
                self.assertEqual(self.fixture_targets(path), prior_targets)
                self.assertEqual(self.fixture_targets(path, "build"), set())
                [compiled] = self.fixture_plan(path, "build")
                self.assertIn("checklist-api", compiled[4::2])

    def test_test_edits_are_linted_and_run_as_named_targets(self):
        for path in ("tests/store_admission/main.rs", "tests/store_admission/helper.rs",
                     "tests/store_admission/input.md"):
            with self.subTest(path=path):
                commands = self.planned(f"{DIFF_ROOT}/{path}", "check")
                flags = ["--locked", "-p", "checklist-difftest", "--test", "store_admission"]
                self.assertEqual(commands, [
                    ["./scripts/check-quality.sh", "--source-only"],
                    ["cargo", "clippy", *flags, "--", "-D", "warnings"],
                    ["cargo", "test", *flags],
                ])

    def test_shared_differential_paths_select_every_gate(self):
        for path in ("src/lib.rs", "tests/common/mod.rs", "tests/common/input.md",
                     "fixtures/schema.json", "fixtures/input.md"):
            with self.subTest(path=path):
                [command] = self.planned(f"{DIFF_ROOT}/{path}")
                self.assertEqual(command[command.index("--test") + 1::2],
                                 ["catalog", "extra", "harness", "identity", "media_decisions_terminal",
                                  "object_lifecycle", "owner_slice", *sorted(PARITY_GATES),
                                  "retention_records", "s3_backend",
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

    def test_client_stdio_gate_prebuilds_the_real_and_synthetic_shims(self):
        packages = [*PACKAGES[:-1], package("checklist-difftest", tests=[
            ("client_protocol", "tests/client_protocol.rs"),
        ])]
        with patch("affected.workspace_packages", return_value=packages):
            _, commands, gates = plan(ROOT, {f"{DIFF_ROOT}/tests/client_protocol/stdio.rs"}, "test")
        self.assertEqual(gates, {"client_protocol"})
        self.assertEqual(commands, [
            CLIENT_FIXTURE_BUILD,
            ["cargo", "test", "--locked", "-p", "checklist-difftest", "--test", "client_protocol"],
        ])

    def test_move_verifier_fixture_selects_its_destination_gate(self):
        packages = [*PACKAGES[:-1], package("checklist-difftest", tests=[
            ("move_import", "tests/move_import.rs"), ("move_verify", "tests/move_verify.rs"),
        ])]
        with patch("affected.workspace_packages", return_value=packages):
            _, commands, gates = plan(ROOT, {f"{DIFF_ROOT}/fixtures/7Ac/test_verify.py"}, "test")
        self.assertEqual(gates, {"move_verify"})
        self.assertEqual(commands, [
            ["cargo", "build", "--locked", "-p", "checklist-cli", "--bin", "checklist"],
            ["cargo", "test", "--locked", "-p", "checklist-difftest", "--test", "move_verify"],
        ])

    def test_identity_fixture_selects_consuming_gates(self):
        self.assertEqual(self.planned(f"{DIFF_ROOT}/tests/identity/fixtures.rs"), [
            ["cargo", "test", "--locked", "-p", "checklist-difftest",
             "--test", "catalog", "--test", "harness", "--test", "identity", "--test", "media_decisions_terminal",
             "--test", "object_lifecycle", "--test", "owner_slice", *PARITY_FLAGS,
             "--test", "retention_records"],
        ])

    def test_shared_parity_fixture_selects_all_parity_targets(self):
        self.assertEqual(self.planned(f"{DIFF_ROOT}/tests/parity/tickets.rs"), [
            ["cargo", "test", "--locked", "-p", "checklist-difftest", *PARITY_FLAGS],
        ])

    def test_parity_modules_keep_every_reference_parity_target(self):
        for path in ("storage/restore.rs", "communication/worker.rs"):
            with self.subTest(path=path):
                self.assertEqual(self.planned(f"{DIFF_ROOT}/tests/parity/{path}"), [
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

    def test_build_keeps_library_and_gates_from_the_same_path(self):
        paths = {f"{DIFF_ROOT}/src/move_verify/storage_projection.py"}
        difftest = package("checklist-difftest", tests=[("move_verify", "tests/move_verify.rs")])
        with patch("affected.workspace_packages", return_value=[difftest]):
            _, commands, _ = plan(ROOT, paths, "build")
        self.assertEqual(commands, [
            ["cargo", "build", "--locked", "-p", "checklist-difftest"],
            ["cargo", "test", "--locked", "-p", "checklist-difftest",
             "--test", "move_verify", "--no-run"],
        ])

    def test_build_keeps_the_differential_library_and_named_test_selections(self):
        paths = {f"{DIFF_ROOT}/src/lib.rs", f"{DIFF_ROOT}/tests/server_base.rs"}
        with patch("affected.workspace_packages", return_value=PACKAGES):
            _, commands, _ = plan(ROOT, paths, "build")
        self.assertEqual(commands, [
            ["cargo", "build", "--locked", "-p", "checklist-difftest"],
            ["cargo", "test", "--locked", "-p", "checklist-difftest",
             "--test", "server_base", "--no-run"],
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

    def test_ready_catalog_runs_while_parity_is_delegated(self):
        changed = {f"{DIFF_ROOT}/tests/{path}"
                   for path in ("catalog.rs", "object_retention/backup_identity.rs")}
        output = StringIO()
        with (patch.dict("os.environ", dict.fromkeys(SERVICE_GATES["catalog"], "disposable"),
                         clear=True),
              patch("affected.workspace_packages", return_value=PACKAGES),
              patch("affected.ROOT", ROOT),
              patch("affected.git_changed_paths", return_value=changed),
              patch("affected.subprocess.run") as run,
              patch("sys.argv", ["affected.py", "--mode", "test", "--run"]),
              redirect_stdout(output)):
            self.assertEqual(main(), 2)
        self.assertIn("parity_storage assembled cases delegated", output.getvalue())
        self.assertNotIn("catalog assembled cases delegated", output.getvalue())
        self.assertEqual([call.args[0] for call in run.call_args_list], [
            ["cargo", "test", "--locked", "-p", "checklist-difftest", "--test", "catalog",
             "--test", "parity_storage"],
            ["cargo", "test", "--locked", "-p", "checklist-difftest", "--test", "catalog",
             "--features", "assembled-3i"],
        ])

    def test_workspace_runs_ready_assembled_gates_with_partial_inputs(self):
        with patch.dict("os.environ", dict.fromkeys(SERVICE_GATES["catalog"], "disposable"),
                        clear=True):
            _, commands, _ = plan(ROOT, {"Cargo.lock"}, "test")
        self.assertEqual(commands, [
            CLIENT_FIXTURE_BUILD,
            ["cargo", "test", "--locked", "--workspace"],
            ["cargo", "test", "--locked", "-p", "checklist-difftest", "--test", "catalog",
             "--test", "catalog_scoped",
             "--test", "native_desktop", "--test", "native_handoff", "--test", "parity_projects",
             "--features", "assembled-3i"],
        ])


if __name__ == "__main__":
    unittest.main()
