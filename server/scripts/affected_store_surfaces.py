"""Per-surface difftest ownership for routed API and identity crates (CL-1016).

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
    "pass36_host_delivery", "pass36_skill_catalog", "pass36_triage_handoff", "pass36_worker_resume",
)
_PASS_39_CORE = ("pass39_cl719", "pass39_cl720", "pass39_cl722", "pass39_cl723", "pass39_cl724")
_PASS_39_ALL = (*_PASS_39_CORE, "pass39_cl725", "pass39_cl726")
_PASS_40_CORE = ("pass40_cl730", "pass40_cl731", "pass40_cl806")
_PASS_40_MCP = (*_PASS_40_CORE, "pass40_cl821", "pass40_cl839")
_PASS_31_35 = ("pass31", "pass32", "pass33", "pass34", "pass35")
_MEDIA_API = (
    "media_authoring", "media_decisions", "media_example_read_parity", "media_intake",
    "media_projection_parity", "media_schema_contract",
)
_BROWSER_READERS = (
    "browser_media_review", "browser_owner_writes", "browser_reader", "browser_reader_m2",
    "browser_reader_m3", "browser_requests", "browser_ticket_records", "browser_tickets",
    "browser_workspace_overview", "browser_workspace_people",
)
_WORKFLOW_TAIL = (
    "projects", "provider_operability", "review", "review_prepare_parity", "scenarios",
    "storage_projection_parity", "ticket_context_parity", "ticket_search", "triages",
    "workflow_effort", "workflow_effort_compare",
)

SURFACE_GATES = {
    "checklist-api-backup": (
        "activity", "backup_capture", "backup_records", "event_fences", "incremental_backups",
        "job_wakeups", "mcp_error_recovery", "object_retention", *_PARITY,
        "pass36_skill_catalog", "pass39_cl723", "pass40_cl806", "project_transfer", "projects",
        "retention_job_scope", "scenarios", "store_admission", "triages", "workload_budgets",
    ),
    "checklist-api-catalog": (
        "assembly", "authority", "browser_media_review", "browser_owner_writes", "browser_reader",
        "browser_tickets", "catalog_discovery", "client_protocol", "communication", "compact_lists",
        "container_folder", "conversation_proof", "harness", "mcp_error_recovery", *_MEDIA_API,
        "native_cli", "native_container", "native_handoff", "owner_attempt_policy_parity",
        "owner_slice", "owner_workspace_binding", *_PARITY, "pass31", "pass35", *_PASS_36,
        *_PASS_39_CORE, *_PASS_40_CORE, *_WORKFLOW_TAIL,
    ),
    "checklist-api-commands": (
        "assembly", "authority", "browser_media_review", "browser_owner_writes", "browser_reader",
        "browser_tickets", "catalog_discovery", "client_protocol", "communication", "compact_lists",
        "container_folder", "conversation_proof", "harness", "mcp_error_recovery", *_MEDIA_API,
        "native_cli", "native_container", "native_desktop", "native_handoff",
        "owner_attempt_policy_parity", "owner_slice", "owner_workspace_binding", *_PARITY,
        *_PASS_31_35, *_PASS_36, *_PASS_39_ALL, *_PASS_40_MCP, *_WORKFLOW_TAIL,
    ),
    "checklist-api-identity": (
        "activity", "assembly", "authority", "automatic_machine_host", "backup_records",
        *_BROWSER_READERS, "client_protocol", "communication", "container_folder",
        "conversation_proof", "event_fences", "existing_machine_grants", "existing_machine_host",
        "harness", "identity", "large_board", "native_capture", "native_cli", "native_container",
        "native_desktop", "native_handoff", "native_t3", "object_lifecycle", "owner_agents",
        "owner_attempt_policy_parity", "owner_inbox", "owner_slice", *_PARITY,
        "pass36_host_delivery", "pass36_skill_catalog", "physical_host_enrollment",
        "project_transfer", "projects", "scenarios", "triages", "workspace_projection_parity",
        "workspace_routes",
    ),
    "checklist-api-integrations": (
        "authority", "browser_owner_writes", "browser_reader_m2", "client_protocol",
        "communication", "compact_lists", "conversation_proof", "media_schema_contract",
        "native_cli", *_PARITY, "pass31", "pass36_skill_catalog", "pass39_cl720", "pass39_cl722",
        "pass39_cl723", *_PASS_40_CORE, "projects", "scenarios", "store_admission", "triages",
        "workflow_effort", "workflow_effort_compare",
    ),
    "checklist-api-mcp": (
        "authority", "browser_owner_writes", "catalog_discovery", "client_protocol",
        "communication", "compact_lists", "container_folder", "conversation_proof", "harness",
        "mcp_error_recovery", "media_schema_contract", "native_cli", "native_container",
        "native_desktop", "native_handoff", *_PARITY, *_PASS_31_35, *_PASS_36, *_PASS_39_ALL,
        *_PASS_40_MCP, "projects", "scenarios", "ticket_context_parity", "ticket_search",
        "triages", "workflow_effort", "workflow_effort_compare",
    ),
    "checklist-api-objects": (
        "attachment_read_replay", "backup_capture", "browser_owner_writes", "browser_reader_m2",
        "browser_tickets", "client_protocol", "container_folder", "identity",
        "incremental_backups", "native_capture", "native_container", "object_lifecycle",
        "object_retention", *_PARITY, "pass34", "pass35", "pass36_skill_catalog",
        "pass36_triage_handoff", "pass36_worker_resume", "pass40_cl731", "pass40_cl806",
        "projects", "retention_job_scope", "scenarios", "storage_catalog_settlement",
        "ticket_context_parity", "triages", "upload_reissue_parity", "workflow_effort",
        "workflow_effort_compare", "workload_budgets",
    ),
    "checklist-api-reads": (
        "authority", "automatic_machine_host", *_BROWSER_READERS, "catalog_discovery",
        "client_protocol", "communication", "compact_lists", "container_folder",
        "conversation_proof", "existing_machine_grants", "existing_machine_host", "harness",
        "large_board", "mcp_error_recovery", "media_authoring", "media_intake",
        "media_projection_parity", "media_schema_contract", "native_cli", "native_container",
        "native_desktop", "native_handoff", "object_lifecycle", "owner_inbox", "owner_slice",
        *_PARITY, *_PASS_31_35, *_PASS_36, *_PASS_39_ALL, *_PASS_40_MCP, "projects",
        "provider_operability", "review_prepare_parity", "scenarios", "storage_projection_parity",
        "ticket_context_parity", "ticket_search", "triages", "upload_reissue_parity",
        "workflow_effort", "workflow_effort_compare", "workspace_projection_parity",
        "workspace_routes",
    ),
    "checklist-store-identity-access": (
        "activity", "assembly", "attachment_read_replay", "authority", "automatic_machine_host",
        "backup_attention_parity", "backup_capture", "backup_records", *_BROWSER_READERS,
        "cl1006_batch_and_keyset", "communication", "compact_lists", "container_folder",
        "conversation_proof", "event_fences", "existing_machine_grants", "existing_machine_host",
        "harness", "identity", "incremental_backups", "job_wakeups", "large_board",
        "mcp_error_recovery", *_MEDIA_API, "media_decisions_terminal", "native_capture",
        "native_cli", "native_container", "native_desktop", "native_handoff", "native_proof_level",
        "native_t3", "object_lifecycle", "object_retention", "owner_agent_roster", "owner_agents",
        "owner_attempt_policy_parity", "owner_inbox", "owner_slice", "owner_workspace_binding",
        *_PARITY, *_PASS_31_35, *_PASS_36, *_PASS_39_ALL, "pass40_cl729", *_PASS_40_MCP,
        "pass40_cl834", "pass40_cl845", "pass40_cl869", "pass43_cl888", "physical_host_enrollment",
        "project_transfer", "proof_fix8_machine_fence", "proof_fix8_sender_notice",
        "reference_layout", "retention_job_scope", "retention_measure", "retention_records",
        "storage_catalog_settlement", "storage_incomplete_retirement", "store_admission",
        "upload_reconcile", "upload_reissue_parity", "workload_budgets",
        "workspace_projection_parity", "workspace_routes", *_WORKFLOW_TAIL,
    ),
    "checklist-store-identity-service": (
        "activity", "assembly", "authority", "backup_capture", "browser_media_review",
        "browser_owner_writes", "browser_reader", "browser_reader_m2", "browser_requests",
        "browser_tickets", "catalog_discovery", "cl1006_batch_and_keyset", "communication",
        "compact_lists", "container_folder", "conversation_proof", "harness", "identity",
        "mcp_error_recovery", *_MEDIA_API, "native_capture", "native_cli", "native_container",
        "native_desktop", "native_handoff", "owner_agents", "owner_attempt_policy_parity",
        "owner_inbox", "owner_slice", "owner_workspace_binding", *_PARITY, "pass31", "pass32",
        "pass35", *_PASS_36, "pass39_cl719", "pass39_cl720", "pass39_cl723", "pass39_cl724",
        "pass40_cl731", "proof_fix8_machine_fence", "proof_fix8_sender_notice",
        "workload_budgets", *_WORKFLOW_TAIL,
    ),
}
