"""Tightened store-area routing, tightness, and soundness tests for affected.py."""

import unittest
from unittest.mock import patch

import affected
from affected import GATE_PACKAGES, WorkspaceRoutes, plan
from affected_store import STORE_FACADE, reverse_dependents
from affected_store_audit import independent_required_gates
from affected_store_passes import PASS_GATE_SPECS
from test_affected import FIXTURE_TARGETS, PACKAGES, ROOT, package


_DOMAIN_EXCLUDED = {
    "server_base", "s3_backend", "deployed_edge", "mac_supervisor", "object_lifecycle",
    "attachment_read_replay", "physical_host_enrollment",
    "backup_attention_parity", "storage_incomplete_retirement",
}
_COMM_EXCLUDED = {"server_base", "object_lifecycle", "s3_backend", "deployed_edge", "mac_supervisor"}
# (crate, required_gates, excluded_gates, unrelated_crate, max_gates)
# Pass 30 raised tickets, triage, review (60 -> 63), communication (68 -> 69) and
# media-authoring (66 -> 68) by three gates: CL-570 ticket_search and CL-639
# compact_lists read these crates through their project-access, project-service and
# agent-service dependents, and CL-638 rule_gate_inventory reads every crate's source.
# Batch 2 raised communication (69 -> 70), backup-records (26 -> 28) and records-service
# (24 -> 25, CL-674 guard) by the CL-698 retention_job_scope and CL-682 retention_measure
# targets, which compile the identity fixture and the retention SQL these crates feed.
# CL-691 raised tickets (63 -> 64), media-authoring (68 -> 69) and backup-records
# (28 -> 29) because their src/lib.rs files contain sqlx query sites and now select
# the sql_plans build guard.
# CL-695 raised tickets (64 -> 65), triage (63 -> 64), communication (70 -> 71),
# review (63 -> 64), media-authoring (69 -> 70) and project-service (50 -> 51) by
# one gate for the large_board difftest target via project-access/activity-service.
# CL-704 raised communication (71 -> 72), backup-records (29 -> 30) and records-service
# (25 -> 26, CL-674 guard) by one gate for the incremental_backups difftest target
# (which runs prepare_event_window via activity-service plus backup/retention records).
# Pass 31 (CL-T157) raised tickets (65 -> 66), triage (64 -> 65), communication (72 -> 73),
# review (64 -> 65), media-authoring (70 -> 71) and project-service (51 -> 52) by one gate
# for the pass31 difftest target covering CL-705, CL-572, CL-563, and CL-641..CL-645.
# Pass 32 (CL-T158) and Pass 33 (CL-T159) map pass32 and pass33 (+2 on tickets/triage/
# communication/review/media-authoring/agent-service/project-service; +1 on native-service).
# Pass 34 (CL-T160) maps pass34 (+1 on tickets/triage/communication/review/media-authoring/
# backup-records/agent-service/project-service/project-access/operations and records-service).
# Pass 35 (CL-T147) maps pass35 (+1 on tickets/triage/communication/media-authoring/
# backup-records/project-service/operations/records-service).
# Pass 36 (CL-T161) maps pass36_skill_catalog, pass36_worker_resume, pass36_host_delivery
# and pass36_triage_handoff (+4 on tickets/triage/communication/review/media-authoring/
# agent-service; +3 on project-service; +2 on media-intake/media-service; +1 on
# backup-records/records-service), and CL-666 maps workflow_effort_compare (+1 on
# tickets/triage/communication/review/media-authoring/media-intake/media-service/
# agent-service/owner-service/project-access/project-service).
# CL-734 raises project-access (41 -> 42): the authority target now reads browser-reader
# ticket rows through project-access to prove active-attempt wait and progress.
# CL-784 raises communication (85 -> 86): the upload_reconcile target builds the identity
# fixture, which compiles the communication store.
# CL-885 maps the 16 targets of passes 39 and 40, which were added without an owner, and gives
# backup_capture the areas that round_files.rs uses since CL-844. The numbers grow by the targets
# that the independent audit asks for, and by no other: tickets, triage, review 9 (cl719, 720, 724,
# 729, 731, 806, 834, 839, 845) + backup_capture; communication 16 (all; it had 86 of 87) +
# backup_capture; media-authoring the 9 and cl869 + backup_capture (82 of 83); backup-records and
# records-service 5 (cl723, 806, 834, 845, 869; they had one free and backup_capture already);
# media-intake and media-service 4 (cl729, 731, 806, 839) + backup_capture; agent-service 5 (cl719,
# 720, 806, 834, 845); owner-service 3 (cl719, 720, 806); project-access the same 3 +
# backup_capture; project-service 7 (cl719, 720, 729, 731, 806, 834, 839) + backup_capture;
# production-service and operations 2 (cl834, 869). test_pass_targets_select_only_what_they_use
# holds this for every row.
# CL-965 adds seven browser gates via project-access (tickets, triage, review,
# project-service), four via agent-service, three via owner-service, one via
# media-service/intake, and pass43_cl888 via production, operations and both
# records services. Communication and media-authoring see all eight.
BROWSER_READS = {
    "browser_requests", "browser_media_review", "browser_tickets", "browser_ticket_records",
    "browser_workspace_overview", "browser_workspace_people", "workspace_routes",
}
SHARED_GATES = BROWSER_READS | {"pass43_cl888"}
STORE_AREA_CASES = (
    ("checklist-store-tickets", {"projects", "triages", "review", "authority", "ticket_context_parity", "catalog", "sql_plans"},
     _DOMAIN_EXCLUDED, "checklist-store-backup-records", 94),
    ("checklist-store-triage", {"triages", "review", "authority", "parity_workflow", "catalog"},
     _DOMAIN_EXCLUDED, "checklist-store-backup-records", 93),
    ("checklist-store-communication", {"communication", "activity", "parity_communication", "catalog"},
     _COMM_EXCLUDED, "checklist-store-backup-records", 112),
    ("checklist-store-review", {"review", "review_prepare_parity", "authority", "parity_workflow", "catalog"},
     _DOMAIN_EXCLUDED, "checklist-store-tickets", 93),
    ("checklist-store-media-authoring",
     {"media_authoring", "media_intake", "media_decisions", "owner_inbox", "parity_media", "catalog", "sql_plans"},
     _COMM_EXCLUDED, "checklist-store-tickets", 102),
    ("checklist-store-backup-records",
     {"backup_records", "backup_attention_parity", "storage_incomplete_retirement", "object_retention",
      "backup_capture", "incremental_backups", "store_admission", "parity_storage", "identity", "mcp_error_recovery",
      "browser_owner_writes", "catalog", "sql_plans"},
     {"projects", "triages", "review", "media_authoring", "communication", "owner_inbox"},
     "checklist-store-tickets", 42),
    ("checklist-store-media-intake",
     {"media_intake", "media_decisions", "media_example_read_parity", "media_schema_contract",
      "upload_reissue_parity", "parity_media", "scenarios", "owner_inbox", "catalog"},
     {"projects", "triages", "review", "authority", "backup_records", "identity"},
     "checklist-store-tickets", 30),
    ("checklist-store-records",
     {"backup_records", "project_transfer", "parity_storage", "scenarios"},
     {"projects", "triages", "review", "authority", "media_authoring", "communication", "identity"},
     "checklist-store-tickets", 10),
    ("checklist-store-agent-service",
     {"automatic_machine_host", "existing_machine_host", "browser_reader_m2", "browser_owner_writes",
      "owner_agents", "owner_agent_roster", "native_t3", "native_handoff", "parity_communication",
      "parity_projects", "parity_storage", "parity_workflow", "parity_media", "projects",
      "scenarios", "ticket_context_parity", "review_prepare_parity", "triages", "catalog"},
     {"backup_records", "media_authoring", "media_intake", "project_transfer", "owner_inbox"},
     "checklist-store-tickets", 47),
    ("checklist-store-native-service",
     {"automatic_machine_host", "native_capture", "native_cli", "native_desktop",
      "native_handoff", "native_container", "container_folder", "owner_agents", "owner_agent_roster",
      "parity_communication", "catalog"},
     {"projects", "triages", "review", "backup_records", "media_authoring", "owner_inbox"},
     "checklist-store-tickets", 21),
    ("checklist-store-owner-service",
     {"projects", "triages", "review", "review_prepare_parity", "native_capture", "workflow_effort",
      "workflow_effort_compare", "mcp_error_recovery", "scenarios", "browser_reader",
      "browser_reader_m2", "browser_reader_m3", "owner_slice", "owner_inbox",
      "owner_workspace_binding", "store_admission", "catalog"},
     {"backup_records", "media_intake", "media_decisions", "project_transfer",
      "automatic_machine_host", "existing_machine_host"},
     "checklist-store-tickets", 45),
    ("checklist-store-project-access",
     {"triages", "native_capture", "native_handoff", "workflow_effort", "workflow_effort_compare",
      "retention_records", "media_authoring", "identity", "native_container", "container_folder",
      "existing_machine_grants", "owner_workspace_binding", "mcp_error_recovery",
      "browser_owner_writes", "browser_reader_m3", "scenarios", "ticket_context_parity",
      "parity_workflow", "review", "projects", "project_transfer", "authority", "catalog"},
     {"backup_records", "media_intake", "media_decisions", "owner_inbox", "owner_slice",
      "automatic_machine_host", "existing_machine_host", "object_lifecycle"},
     "checklist-store-backup-records", 56),
    ("checklist-store-project-service",
     {"native_container", "container_folder", "owner_workspace_binding", "existing_machine_grants", "native_capture",
      "native_handoff", "retention_records", "browser_owner_writes", "projects", "triages",
      "review", "authority", "communication", "store_admission", "owner_inbox", "catalog"},
     {"backup_records", "owner_slice", "automatic_machine_host",
      "existing_machine_host", "object_lifecycle"},
     "checklist-store-backup-records", 79),
)


class AffectedStoreTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.real_root = affected.ROOT
        cls.packages = affected.workspace_packages(cls.real_root)
        cls.routes = WorkspaceRoutes(cls.real_root, cls.packages)
        cls.crate_dirs = {name: folder.relative_to(cls.real_root).as_posix() for folder, name in cls.routes.roots.items()}
        cls.required_by_crate = independent_required_gates(cls.real_root, cls.routes)

    def test_store_area_edits_select_only_genuine_dependents_and_mapped_gates(self):
        for crate, required_gates, excluded_gates, unrelated_crate, max_gates in STORE_AREA_CASES:
            path = f"{self.crate_dirs[crate]}/src/lib.rs"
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
                self.assertLessEqual(len(test_gates), max_gates)

    def test_untracked_and_mixed_store_files_keep_exact_cargo_closure(self):
        for crate, *_ in STORE_AREA_CASES:
            existing = f"{self.crate_dirs[crate]}/src/lib.rs"
            untracked = f"{self.crate_dirs[crate]}/src/new_untracked_module.rs"
            with self.subTest(crate=crate):
                for mode in ("build", "test"):
                    focused = plan(self.real_root, {existing}, mode, routes=self.routes)[1]
                    mixed = plan(self.real_root, {existing, untracked}, mode, routes=self.routes)[1]
                    self.assertEqual(mixed, focused)
                    untracked_cmds = plan(self.real_root, {untracked}, mode, routes=self.routes)[1]
                    sqlx_lib_crates = {
                        "checklist-store-backup-records",
                        "checklist-store-tickets",
                        "checklist-store-media-authoring",
                    }
                    if crate in sqlx_lib_crates and mode == "test":
                        # src/lib.rs has a sqlx site so it selects sql_plans; an untracked
                        # non-SQL file keeps the exact same Cargo closure without sql_plans.
                        stripped = [[x for i, x in enumerate(cmd)
                                     if not (x == "--test" and i + 1 < len(cmd) and cmd[i + 1] == "sql_plans")
                                     and x != "sql_plans"] for cmd in focused]
                        self.assertEqual(untracked_cmds, stripped)
                    else:
                        self.assertEqual(untracked_cmds, focused)

    def test_every_difftest_target_is_mapped_and_all_71_crates_are_sound(self):
        self.assertEqual(set(self.routes.targets) - set(GATE_PACKAGES), set())
        missed = []
        for crate in sorted(self.routes.dependencies):
            _, _, gates = self.routes.for_path(f"{self.crate_dirs[crate]}/src/lib.rs", build_only=False)
            if missing := sorted(self.required_by_crate.get(crate, set()) - gates):
                missed.append(f"{crate}: missing {missing}")
            if crate.startswith("checklist-store-"):
                self.assertTrue(gates, f"{crate} must select at least one difftest gate")
        self.assertEqual(missed, [], "Missed difftest gates:\n" + "\n".join(missed))

    def test_pass_targets_select_only_what_they_use(self):
        """A row may name no crate that the target does not need, so its numbers above cannot grow by a guess."""
        for target in PASS_GATE_SPECS:
            with self.subTest(target=target):
                needed = {crate for crate, targets in self.required_by_crate.items() if target in targets}
                self.assertEqual(GATE_PACKAGES[target] - affected.REGISTRY_FIXTURE_PACKAGES - needed, set())

    def test_shared_gate_counts_follow_the_source_audit(self):
        # Each increase above must consist solely of targets the independent
        # source scan requires after following non-umbrella Cargo edges.
        areas = {crate for crate, *_ in STORE_AREA_CASES}
        areas.update(f"checklist-store-{name}" for name in (
            "production-service", "operations", "records-service", "media-service",
            "workspace-queries", "workspace-overview", "workspace-people",
        ))
        for crate in sorted(areas):
            with self.subTest(crate=crate):
                path = f"{self.crate_dirs[crate]}/src/lib.rs"
                gates = self.routes.for_path(path, build_only=False)[2]
                self.assertEqual(gates & SHARED_GATES, self.required_by_crate[crate] & SHARED_GATES)
        for gate in BROWSER_READS:
            needed = {crate for crate, targets in self.required_by_crate.items() if gate in targets}
            self.assertEqual(GATE_PACKAGES[gate] - needed, {"checklist-web-gateway"}, gate)

    def test_shared_gate_dependencies_and_cli_boundary(self):
        cases = {
            "checklist-web-gateway": BROWSER_READS,
            "checklist-web-core": SHARED_GATES - {"pass43_cl888"},
            "checklist-transfer-edge": {"browser_media_review"},
            "checklist-client": set(),
            "checklist-object-operations": SHARED_GATES,  # also a dependency of the registry
            "checklist-store-native-service": set(),
            "checklist-store-retention": SHARED_GATES,
            "checklist-store-workspace-people": BROWSER_READS,
            "checklist-store-workspace-overview": BROWSER_READS,
        }
        for crate, expected in cases.items():
            with self.subTest(crate=crate):
                path = f"{self.crate_dirs[crate]}/src/lib.rs"
                self.assertEqual(self.routes.for_path(path, False)[2] & SHARED_GATES, expected)
        direct = {g for g in SHARED_GATES if "checklist-object-operations" in GATE_PACKAGES[g]}
        self.assertEqual(direct, {"browser_media_review", "browser_ticket_records"})
        cli = {"client_protocol", "parity_storage_access"}
        for name in ("tickets", "triage"):
            packages, _, gates = self.routes.for_path(f"crates/checklist-store-{name}/src/lib.rs", False)
            self.assertNotIn("checklist-cli", packages)
            self.assertFalse(gates & cli)
        self.assertLessEqual(cli, self.routes.for_path("crates/checklist-cli/src/main.rs", False)[2])

    def test_external_browser_fixtures_reach_the_full_plan(self):
        readme = "deploy/nalgrove/README.md"
        readers = {"browser_media_review", "browser_owner_writes", "browser_reader_m3", "incremental_backups", "native_container"}
        shared = "apps/macos/Tests/Shared"
        cases = {
            readme: readers,
            f"{shared}/change-families.json": {"browser_tickets"},
            f"{shared}/next-step.json": {"browser_tickets"},
            f"{shared}/live-classes.json": {"browser_requests"},
            # Every suite whose answers a shared page of the Mac app reads (CL-993).
            f"{shared}/page-names.json": SHARED_GATES - {"pass43_cl888", "workspace_routes"},
            f"{shared}/page-answers.json": SHARED_GATES - {"pass43_cl888", "workspace_routes"},
        }
        for path, expected in cases.items():
            for mode in ("build", "test", "check"):
                with self.subTest(path=path, mode=mode):
                    _, commands, gates = plan(self.real_root, {path}, mode, routes=self.routes)
                    targets = {name for cmd in commands for flag, name in zip(cmd, cmd[1:]) if flag == "--test"}
                    self.assertEqual(targets, expected)
                    self.assertEqual(gates, expected - {"native_container"})
                    self.assertEqual(any(cmd[0] == "node" for cmd in commands), path != readme and mode != "build")
        with patch("affected.workspace_packages") as metadata:
            _, commands, gates = plan(self.real_root, {"deploy/nalgrove/other.md", "deploy/local/README.md"}, "test")
            self.assertEqual((commands, gates), ([], set()))
            metadata.assert_not_called()

    def test_shared_gate_fixtures_and_postgres_setup(self):
        tickets = {"browser_tickets", "browser_ticket_records"}
        cases = {
            "browser_reader/net.rs": BROWSER_READS,
            "browser_support/mod.rs": tickets | {"browser_workspace_people"},
            "browser_ticket_records/pg_counter.rs": tickets,
            "browser_reader_m2/caching_fixture.rs": {"browser_media_review", "browser_requests"},
            "browser_requests/seed.sql": {"browser_requests"},
            "review/setup.rs": {"browser_requests"},
            "retention_records/table_gate.rs": {"pass43_cl888"},
        }
        for fixture, expected in cases.items():
            path = f"crates/checklist-difftest/tests/{fixture}"
            _, _, gates = plan(self.real_root, {path}, "test", routes=self.routes)
            self.assertEqual(gates & SHARED_GATES, expected, fixture)
        for gate in SHARED_GATES:
            path = self.routes.test_sources[gate]
            _, _, gates = plan(self.real_root, {path}, "test", routes=self.routes)
            self.assertEqual(gates, {gate}, path)
            self.assertEqual(affected.SERVICE_GATES[gate], (affected.DATABASE_URL,))

    def test_cl674_regression_guards_cover_service_access_and_registry_gates(self):
        registry_required = {
            "projects", "authority", "review", "communication", "activity", "media_authoring",
            "media_decisions_terminal", "media_intake", "owner_agents",
            "owner_inbox", "owner_slice", "project_transfer", "retention_records", "triages",
        }
        _, _, gates = self.routes.for_path(f"{self.crate_dirs['checklist-api-registry']}/src/lib.rs", build_only=False)
        self.assertLessEqual(registry_required, gates)
        for crate, expected, max_gates in (
            ("checklist-store-production-service", {"parity_media", "parity_projects", "backup_records"}, 24),
            ("checklist-store-operations", {"parity_media", "parity_projects", "projects", "media_authoring", "triages"}, 29),
            ("checklist-store-records-service", {"parity_media", "backup_records", "retention_records", "incremental_backups"}, 42),
            ("checklist-store-native-service", {"parity_communication", "native_handoff"}, 21),
            ("checklist-store-media-service", {"owner_inbox", "media_authoring", "parity_media"}, 30),
            ("checklist-store-activity-service", {"activity", "parity_streams", "native_desktop", "catalog"}, 55),
            ("checklist-store-identity-service", {"identity", "authority", "native_desktop", "catalog"}, 81),
            ("checklist-council", {"review", "authority", "parity_workflow", "catalog"}, 62),
            ("checklist-api-integrations", {"browser_owner_writes", "store_admission", "catalog"}, 40),
            ("checklist-api-objects", {"object_lifecycle", "attachment_read_replay", "storage_catalog_settlement", "catalog"}, 45),
            ("checklist-api-backup", {"object_retention", "backup_capture", "incremental_backups", "catalog"}, 32),
            ("checklist-api-mcp", {"mcp_error_recovery", "media_authoring", "media_schema_contract", "catalog"}, 58),
            ("checklist-api-catalog", {"catalog_discovery", "media_schema_contract", "pass33", "pass34", "catalog"}, 70),
            ("checklist-api-identity", {"identity", "browser_reader", "native_desktop", "catalog"}, 60),
            ("checklist-api-commands", {"authority", "communication", "review", "catalog"}, 74),
            ("checklist-api-reads", {"large_board", "browser_tickets", "compact_lists", "catalog"}, 82),
        ):
            _, _, crate_gates = self.routes.for_path(f"{self.crate_dirs[crate]}/src/lib.rs", build_only=False)
            self.assertLessEqual(expected, crate_gates, crate)
            self.assertLessEqual(len(crate_gates), max_gates, crate)

    def test_cl1016_activity_and_identity_service_routing_soundness(self):
        cases = (
            ("checklist-store-activity-service",
             {"pass31", "pass32", "pass40_cl730", "pass40_cl731", "pass40_cl806",
              "parity_communication", "parity_workflow"},
             {"media_authoring", "media_intake", "media_decisions", "object_lifecycle",
              "project_transfer", "automatic_machine_host", "owner_inbox",
              "upload_reconcile", "pass40_cl845", "s3_backend", "server_base"}),
            ("checklist-store-identity-service",
             {"automatic_machine_host", "pass33", "pass34", "pass39_cl722", "pass39_cl725",
              "pass39_cl726", "pass40_cl730", "pass40_cl806", "pass40_cl821", "pass40_cl839"},
             {"backup_attention_parity", "storage_incomplete_retirement", "retention_records",
              "object_lifecycle", "s3_backend", "server_base", "deployed_edge", "mac_supervisor"}),
        )
        for crate, required, excluded in cases:
            _, _, gates = self.routes.for_path(f"{self.crate_dirs[crate]}/src/lib.rs", build_only=False)
            self.assertLessEqual(required, gates, crate)
            self.assertEqual(excluded & gates, set(), crate)

    def test_pass34_gate_registers_evidence_and_review_store_areas(self):
        self.assertIn("pass34", GATE_PACKAGES)
        expected = {
            "checklist-client", "checklist-object-operations", "checklist-store-tickets",
            "checklist-store-authority", "checklist-store-review", "checklist-store-review-mutations",
            "checklist-store-records-service", "checklist-store-retention",
            "checklist-store-retention-effects", "checklist-store-owner-service",
            "checklist-store-agent-service", "checklist-store-project-service",
        }
        self.assertLessEqual(expected, GATE_PACKAGES["pass34"])

    def test_pass35_gate_registers_recovery_and_bulk_store_areas(self):
        self.assertIn("pass35", GATE_PACKAGES)
        expected = {
            "checklist-api-base", "checklist-api-registry", "checklist-api-objects",
            "checklist-object-operations", "checklist-client", "checklist-client-transport",
            "checklist-cli-container-relay", "checklist-transfer-edge", "checklist-store-admission",
            "checklist-store-identity-service", "checklist-store-identity-access",
            "checklist-store-production-service", "checklist-store-retention",
            "checklist-store-retention-effects", "checklist-store-records-service",
            "checklist-store-tickets", "checklist-store-triage", "checklist-store-project-service",
            "checklist-store-activity-service", "checklist-server",
        }
        self.assertLessEqual(expected, GATE_PACKAGES["pass35"])

    def test_pass36_gates_register_daily_workflow_store_areas(self):
        for gate in (
            "pass36_skill_catalog", "pass36_worker_resume", "pass36_host_delivery",
            "pass36_triage_handoff", "workflow_effort_compare",
        ):
            self.assertIn(gate, GATE_PACKAGES)
        self.assertLessEqual(
            {"checklist-client", "checklist-client-transport", "checklist-object-operations",
             "checklist-store-agent-service", "checklist-store-tickets"},
            GATE_PACKAGES["pass36_skill_catalog"],
        )
        self.assertIn("checklist-store-agent-service", GATE_PACKAGES["pass36_worker_resume"])
        self.assertIn("checklist-store-agent-service", GATE_PACKAGES["pass36_triage_handoff"])
        self.assertLessEqual(
            {"checklist-client", "checklist-store-agent-service",
             "checklist-store-native-service", "checklist-store-communication-service"},
            GATE_PACKAGES["pass36_host_delivery"],
        )

    def test_workflow_effort_compare_is_a_database_service_gate(self):
        self.assertEqual(
            affected.SERVICE_GATES["workflow_effort_compare"],
            ("CHECKLIST_TEST_DATABASE_URL",),
        )
        for path in (
            "crates/checklist-store-agent-service/src/my_work.rs",
            "crates/checklist-difftest/tests/workflow_effort_compare/budgets.rs",
        ):
            with self.subTest(service_gate_path=path):
                _, _, gates = plan(self.real_root, {path}, "test", routes=self.routes)
                self.assertIn("workflow_effort_compare", gates)

    def test_unmapped_store_crate_and_unmapped_target_fail_safe(self):
        packages = [
            package("checklist-store-new-area"),
            package("checklist-store-runtime", ["checklist-store-new-area"]),
            package("checklist-difftest", ["checklist-store-runtime"], [
                ("store_admission", "tests/store_admission.rs"), ("brand_new_gate", "tests/brand_new_gate.rs"),
            ]),
        ]
        routes = WorkspaceRoutes(ROOT, packages)
        pkgs, _, gates = routes.for_path("crates/checklist-store-new-area/src/lib.rs", build_only=False)
        self.assertEqual(pkgs, {"checklist-store-new-area", "checklist-store-runtime"})
        self.assertEqual(gates, {"store_admission", "brand_new_gate"})

    def test_deleted_store_fixtures_route_through_store_core(self):
        packages = [p for p in PACKAGES[:-1] if p["name"] not in {STORE_FACADE, "checklist-server"}] + [
            package("checklist-api", ["checklist-store-runtime"]),
            package("checklist-api-registry", ["checklist-api"]),
            package("checklist-server", ["checklist-api-registry"]),
            package("checklist-difftest", ["checklist-server"], tests=[
                (target, f"tests/{target}.rs") for target in sorted(FIXTURE_TARGETS)
            ]),
        ]
        prior_targets = FIXTURE_TARGETS - {"client_protocol", "s3_backend"}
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
