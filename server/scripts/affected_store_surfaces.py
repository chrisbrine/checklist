"""Per-surface difftest ownership for routed API and identity crates (CL-1016 / CL-1017).

Each crate listed here is in ROUTED_AREA_CRATES / STORE_GATE_UMBRELLAS so edits
select only the differential gates that exercise that surface instead of fanning
out through checklist-api-registry or checklist-server to every gate.
"""

STORE_RUNTIME = "checklist-store-runtime"
STORE_GATE_UMBRELLAS = frozenset({
    "checklist-store-identity-service", "checklist-store-identity-access", STORE_RUNTIME,
    "checklist-api-identity", "checklist-api-objects", "checklist-api-backup",
    "checklist-api-catalog", "checklist-api-registry-core", "checklist-api-commands",
    "checklist-api-reads", "checklist-api-mcp", "checklist-api", "checklist-api-registry",
    # External integrations HTTP/MCP API surface (umbrella; CLI uses checklist-integration-bridge).
    "checklist-api-integrations", "checklist-server", "checklist-difftest",
    # Shared test-support crates (CL-1017): route via explicit GATE_PATHS / GATE_PACKAGES.
    "checklist-test-pg", "checklist-test-pg-macros", "checklist-difftest-support",
})
ROUTED_AREA_CRATES = frozenset({
    "checklist-council",
    "checklist-store-identity-service", "checklist-store-identity-access",
    "checklist-api-identity", "checklist-api-objects", "checklist-api-backup",
    "checklist-api-catalog", "checklist-api-commands", "checklist-api-reads",
    "checklist-api-mcp", "checklist-api-integrations",
})

_PARITY = (
    "parity_communication", "parity_media", "parity_projects", "parity_storage",
    "parity_storage_access", "parity_streams", "parity_workflow",
)
_PASS_36 = (
    "pass36_delivery_resume", "pass36_skill_catalog", "pass36_triage_handoff",
)
_PASS_39_ALL = ("pass39_startup_feeds", "pass39_reads_bounds", "pass39_related_impact")
_PASS_40_ALL = ("pass40_context_recovery", "pass43_cl888")
_PASS_31_35 = ("pass31", "pass32_33", "pass34", "pass35")
_MEDIA_API = ("media_authoring", "media_decisions", "media_intake")
_IDENTITY_FIXTURE_GATES = (
    "activity", "backup_records", "cl1006_batch_and_keyset", "communication",
    "container_folder", "identity", "large_board", "mcp_recovery_roles",
    "media_decisions", "media_intake", "native_container", "native_desktop",
    "native_handoff", "owner_agents", "owner_inbox", "owner_slice",
    "pass31", "pass32_33", "pass34", "pass35", "pass36_delivery_resume",
    "pass36_skill_catalog", "pass36_triage_handoff", "pass39_reads_bounds",
    "pass39_related_impact", "pass39_startup_feeds", "pass40_context_recovery",
    "pass43_cl888", "project_transfer", "reference_layout", "retention_job_scope",
    "retention_records", "review", "ticket_context_parity", "workload_budgets",
)
_DB_ONLY_SERVICE_GATES = (
    "cl1006_batch_and_keyset", "container_folder", "integrations_pg", "job_wakeups",
    "large_board", "mcp_recovery_roles", "native_container", "pass31", "pass32_33",
    "pass34", "pass35", "pass36_delivery_resume", "pass36_skill_catalog",
    "pass36_triage_handoff", "pass39_reads_bounds", "pass39_related_impact",
    "pass39_startup_feeds", "pass40_context_recovery", "pass43_cl888",
    "project_transfer", "projects", "reference_layout", "retention_job_scope",
    "review", "ticket_context_parity", "workflow_effort_compare", "workload_budgets",
)
_HTTPS_SUPPORT_GATES = (
    "container_folder", "mcp_recovery_roles", "native_container", "pass31", "pass32_33",
    "pass34", "pass35", "pass36_delivery_resume", "pass36_skill_catalog",
    "pass36_triage_handoff", "pass39_reads_bounds", "pass39_related_impact",
    "pass39_startup_feeds", "pass40_context_recovery", "workflow_effort_compare",
)


def register_support_routing(gate_packages, gate_paths, service_gates, database_url, identity_fixture):
    for gate in _IDENTITY_FIXTURE_GATES:
        existing = gate_paths.get(gate, ())
        gate_paths[gate] = existing if identity_fixture in existing else (identity_fixture, *existing)
    for gate in _DB_ONLY_SERVICE_GATES:
        service_gates.setdefault(gate, (database_url,))
    for gate, inputs in service_gates.items():
        if database_url in inputs and gate in gate_packages:
            gate_packages[gate].update(("checklist-test-pg", "checklist-test-pg-macros"))
        gate_paths[gate] = (*gate_paths.get(gate, ()), "crates/checklist-difftest-support/src/lib.rs")
    for gate in _HTTPS_SUPPORT_GATES:
        gate_paths[gate] = (*gate_paths.get(gate, ()), "crates/checklist-difftest-support/src/https.rs")


_BROWSER_READERS = (
    "browser_media_review", "browser_owner_writes", "browser_reader", "browser_reader_m2",
    "browser_reader_m3", "browser_requests", "browser_ticket_records", "browser_tickets",
    "browser_workspace_overview", "browser_workspace_people",
)
_WORKFLOW_TAIL = (
    "owner_agents", "project_transfer", "projects", "review", "scenarios",
    "ticket_context_parity", "triages", "workflow_effort_compare",
)
_API_MCP_COMMAND_GATES = (
    "authority", "browser_media_review", "browser_owner_writes", "browser_reader",
    "browser_tickets", "catalog_discovery", "client_protocol", "communication",
    "container_folder", "mcp_recovery_roles", *_MEDIA_API,
    "native_cli", "native_container", "native_desktop", "native_handoff",
    "owner_slice", *_PARITY, *_PASS_31_35, *_PASS_36, *_PASS_39_ALL, *_PASS_40_ALL,
    *_WORKFLOW_TAIL,
)

SURFACE_GATES = {
    "checklist-api-backup": (
        "activity", "backup_capture", "backup_records", "identity", "incremental_backups",
        "job_wakeups", "large_board", "mcp_recovery_roles", "object_retention", *_PARITY,
        "pass36_skill_catalog", "project_transfer", "projects",
        "retention_job_scope", "scenarios", "store_admission", "triages", "workload_budgets",
    ),
    "checklist-api-catalog": _API_MCP_COMMAND_GATES,
    "checklist-api-commands": _API_MCP_COMMAND_GATES,
    "checklist-api-identity": (
        "activity", "authority", "backup_records",
        *_BROWSER_READERS, "client_protocol", "communication", "container_folder",
        "identity", "large_board", "native_capture", "native_cli", "native_container",
        "native_desktop", "native_handoff", "native_t3", "object_lifecycle", "owner_agents",
        "owner_inbox", "owner_slice", *_PARITY,
        "pass36_delivery_resume", "pass36_skill_catalog",
        "project_transfer", "projects", "scenarios", "triages", "workspace_routes",
    ),
    "checklist-api-integrations": (
        "authority", "browser_owner_writes", "browser_reader_m2", "client_protocol",
        "communication", "integrations_pg", "mcp_recovery_roles", "media_authoring",
        "native_cli", "native_handoff", *_PARITY, "pass31", "pass36_skill_catalog",
        "pass39_startup_feeds", "pass39_reads_bounds", "pass40_context_recovery",
        "projects", "scenarios", "store_admission", "triages", "workflow_effort_compare",
    ),
    "checklist-api-mcp": (
        "authority", "browser_owner_writes", "catalog_discovery", "client_protocol",
        "communication", "container_folder", "mcp_recovery_roles", "media_authoring",
        "native_cli", "native_container", "native_desktop", "native_handoff",
        *_PARITY, *_PASS_31_35, *_PASS_36, *_PASS_39_ALL, *_PASS_40_ALL,
        "projects", "scenarios", "ticket_context_parity", "triages", "workflow_effort_compare",
    ),
    "checklist-api-objects": (
        "backup_capture", "browser_owner_writes", "browser_reader_m2",
        "browser_tickets", "client_protocol", "container_folder", "identity",
        "incremental_backups", "mcp_recovery_roles", "native_capture", "native_container",
        "object_lifecycle", "object_retention", *_PARITY, "pass34", "pass35",
        "pass36_delivery_resume", "pass36_skill_catalog", "pass36_triage_handoff",
        "pass40_context_recovery", "project_transfer", "projects", "retention_job_scope",
        "scenarios", "ticket_context_parity", "triages", "upload_reconcile",
        "workflow_effort_compare", "workload_budgets",
    ),
    "checklist-api-reads": (
        "authority", *_BROWSER_READERS, "catalog_discovery",
        "client_protocol", "communication", "container_folder", "identity",
        "large_board", "mcp_recovery_roles", "media_authoring", "media_intake",
        "native_cli", "native_container", "native_desktop", "native_handoff",
        "object_lifecycle", "owner_agents", "owner_inbox", "owner_slice",
        *_PARITY, *_PASS_31_35, *_PASS_36, *_PASS_39_ALL, *_PASS_40_ALL,
        "project_transfer", "projects", "review", "scenarios",
        "ticket_context_parity", "triages", "upload_reconcile",
        "workflow_effort_compare", "workspace_routes",
    ),
    "checklist-store-identity-access": (
        "activity", "authority", "backup_capture", "backup_records", *_BROWSER_READERS,
        "catalog_discovery", "cl1006_batch_and_keyset", "communication", "container_folder",
        "identity", "incremental_backups", "job_wakeups", "large_board",
        "mcp_recovery_roles", *_MEDIA_API, "media_decisions_terminal", "native_capture",
        "native_cli", "native_container", "native_desktop", "native_handoff", "native_t3",
        "object_lifecycle", "object_retention", "owner_agents", "owner_inbox", "owner_slice",
        *_PARITY, *_PASS_31_35, *_PASS_36, *_PASS_39_ALL, *_PASS_40_ALL,
        "project_transfer", "reference_layout", "retention_job_scope", "retention_records",
        "store_admission", "upload_reconcile", "workload_budgets", "workspace_routes",
        *_WORKFLOW_TAIL,
    ),
    "checklist-store-identity-service": (
        "activity", "authority", "backup_capture",
        "browser_media_review", "browser_owner_writes", "browser_reader", "browser_reader_m2",
        "browser_requests", "browser_tickets", "catalog_discovery", "cl1006_batch_and_keyset",
        "communication", "container_folder", "identity", "mcp_recovery_roles", *_MEDIA_API,
        "native_capture", "native_cli", "native_container", "native_desktop", "native_handoff",
        "owner_agents", "owner_inbox", "owner_slice", *_PARITY, *_PASS_31_35, *_PASS_36,
        *_PASS_39_ALL, *_PASS_40_ALL, "workload_budgets", *_WORKFLOW_TAIL,
    ),
}
