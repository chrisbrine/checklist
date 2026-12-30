"""Static delegation and module-ownership patterns for affected_store_audit."""

import re

SUB_HARNESS_ENTRIES = {
    "object_lifecycle": "server/crates/checklist-difftest/tests/object_lifecycle/gate.rs",
    "media_intake": "server/crates/checklist-difftest/tests/media_intake/selected.rs",
}
NON_STORE_TARGETS = frozenset({
    "client_protocol", "deployed_edge", "mac_supervisor", "s3_backend", "server_base",
})
CRATE_TOKEN_RE = re.compile(r"\b(checklist_[a-z0-9_]+)\b")
GROUPED_USE_RE = re.compile(
    r"\buse\s+(checklist_(?:api|api_identity|api_objects|api_registry|store_runtime))::\{([^;]+)\}",
)
DIRECT_USE_RE = re.compile(
    r"\b(checklist_(?:api|api_identity|api_objects|api_registry|store_runtime))::([a-z][a-z0-9_]*)\b",
)
MODULE_STORES = {
    "activity": ("activity-service",), "agents": ("agent-service",), "authority": ("authority",),
    "backup_records": ("backup-records", "records-service"), "communication": ("communication-service",),
    "desktop_observations": ("native", "native-service"), "native_handoff": ("native", "native-service"),
    "media_authoring": ("media-authoring", "media-service"), "media_decisions": ("media-decisions", "media-service"),
    "media_intake": ("media-intake", "media-service"), "object_retention": ("backup-records", "records-service"),
    "owner_inbox": ("owner-service",), "owner_settings_slice": ("owner-service", "communication-service"),
    "project_transfer": ("project-transfer", "project-access"), "projects": ("project-access", "project-service"),
    "retention_records": ("retention", "records-service"), "review": ("review-mutations", "review"),
    "source_capture": ("native",), "tickets": ("project-access", "tickets"), "triages": ("project-service", "triage"),
}
API_ONLY_MODULE_STORES = {"triages": ("project-access", "project-service", "triage")}
_MCP_CALL_ARG = r"\s*,\s*(?:&?\s*json!|substitute_placeholders\b|serde_json::|Value::|args\b)"
_ACTIVITY_MCP_CALL = (
    r'"(?:changes_list|history_list|work_health_get|work_health_respond)"' + _MCP_CALL_ARG
)
_IDENTITY_MCP_CALL = (
    r'"(?:policy_(?:apply|propose|acknowledge)|session_update|project_icon_clear|'
    r"service_info|diagnostics_summary|session_attach_task|codex_thread_start|"
    r"work_(?:claim|submit|checkpoint|release|recover|scope_adjust|takeover|"
    r"handoff(?:_offer|_accept|_prepare)?|delegate|child_accept)|"
    r'review_(?:record|request|prepare|draft_save|draft_submit|evidence_add))"'
    + _MCP_CALL_ARG
)
RUNTIME_DELEGATIONS = tuple(
    (crate, re.compile(pattern), store_only) for crate, pattern, store_only in (
        ("checklist-api-registry", r"\.registry(?:_with_objects|_with_config)?\s*\(|Registry::new", False),
        ("checklist-store-project-access",
         r"\b(?:read_project_resource|write_project_resource|project_operation|run_project_operation|"
         r"run_bound_operation|project_access|ProjectTransfer)\b|"
         r'/v1/projects/[^"\']*/(?:tickets|epics|triages|taxonomy|policy)|'
         r"/v1/workspace/(?:activity|overview)\b|"
         r"/v1/commands/(?:project_create|project_edit|project_archive|project_settings_save|"
         r"task_create|task_edit|task_transition|task_archive|task_link|task_bulk_edit|"
         r"epic_create|epic_edit|epic_delete|status_create|tag_create)", True),
        ("checklist-store-project-service",
         r"\b(?:finish_project_setup|project_setup_challenge)\b|"
         r"crate::projects::apply", True),
        ("checklist-store-owner-service",
         r"\b(?:owner_settings_slice|owner_inbox|save_with_settings|read_project_settings)\b|\.workflow_read\s*\(|"
         r'/v1/workspace(?:\?|")|/v1/commands/(?:review_prepare|project_workspace_bind|attachment_reference_save|'
         r"source_execution_reveal)|/v1/queries/(?:task_context|review_context|project_settings_get)|"
         r'/v1/projects/[^"\']*/(?:tickets/[^"\']*/context|review-requests/[^"\']*/context)', True),
        ("checklist-store-agent-service",
         r'/v1/agents(?:/roster|/t3|/[^"\']*/overview|/[^"\']*/received|")|'
         r"\b(?:Read::Ticket(?:Key)?|project_ticket|work_support::status)\b|"
         r'/v1/projects/[^"\']*/tickets/(?:\{|[^"\']+(?:"|\?))', True),
        ("checklist-store-native-service",
         r"\b(?:open_delivery_hints|delivery_hint_page|inactive_delivery_hint|check_delivery_hint_transport|"
         r"desktop_lease|desktop_result|desktop_observation|host_delivery_result|native_handoff_worker|"
         r"native_handoff_prepare|native_handoff_observe)\b|"
         r'/v1/host/(?:deliveries/(?:lease|[^"\']+/result)|observations|delivery-hints)|'
         r"/v1/commands/(?:task_handoff_prepare|session_attach_task|codex_thread_start)", True),
        ("checklist-store-activity-service",
         r"\b(?:activity_events|WakeListener)\b|/v1/workspace/bootstrap|/v1/events\b|"
         r'/tickets/[^"\'\n]*/health|/v1/(?:queries/(?:changes_list|history_list|work_health_get)|'
         r"commands/work_health_respond)|" + _ACTIVITY_MCP_CALL, True),
        ("checklist-store-communication-service",
         r"\b(?:with_pending_notes|record_route_conflict|bounded_inbox|communication_read|communication_write|"
         r"service_status)\b|context_notes::turn|/v1/commands/(?:message_send|message_ack|human_request_)", True),
        ("checklist-store-backup-records",
         r"\b(?:BackupRecords|protect_upgrade|publish_verified_backup|VerifiedBackup|service_backup)\b|"
         r"/v1/commands/backup_create", True),
        ("checklist-store-records-service",
         r"\b(?:BackupRecords|Retention|publish_verified_backup)\b|"
         r'/v1/commands/(?:backup_|task_purge(?:_preview)?|cleanup_job_|storage_missing_|attachment_missing_)|'
         r'"(?:task_purge|task_purge_preview|ticket_cleanup_receipts|backup_create)"', True),
        ("checklist-store-production-service",
         r"\b(?:observe_due_health|production_operation_turn|retention_scan_turn|terminal_media_turn|"
         r"park_media_import|rearm_backup_waiters|service_backup|next_exhausted_backup_create|"
         r"finish_exhausted_backup_create)\b", True),
        ("checklist-store-operations",
         r"\b(?:observe_due_health|production_operation_turn|run_project_operation|run_bound_operation|"
         r"OperationServices|PrivateBinding|PRIVATE_METHODS)\b", True),
        ("checklist-store-media-service",
         r"\b(?:MediaIntake|MediaDecisions|AuthoringAccess|BrowserMedia|browser_media)\b|"
         r"\.(?:write_media|read_media)\s*\(|/v1/(?:commands|queries)/media_", True),
        ("checklist-store-media-intake", r"\b(?:MediaIntake|validate_project_icon)\b", True),
        ("checklist-store-records", r"\bimporter::|\brun_private_operator\b", True),
        ("checklist-store-identity-service",
         r"\b(?:compatibility_write|compatibility_read|connection_access|project_setup_challenge|"
         r"finish_project_setup|desktop_lease|desktop_result|host_delivery_result|desktop_observation|"
         r"open_delivery_hints|delivery_hint(?:s|_page)?|inactive_delivery_hint|"
         r"check_delivery_hint_transport|native_handoff_(?:worker|prepare|observe)|"
         r"read_bound_receipt|raw_bound_message|receipt_address|receipt_response_coverage)\b|"
         r"\.workflow_read\s*\(|/v1/(?:commands|queries|host)/|/mcp\b|" + _IDENTITY_MCP_CALL, True),
        ("checklist-api-mcp",
         r"\b(?:McpClient|mcp_call)\b|/mcp\b|tools/(?:call|list)|jsonrpc", False),
        ("checklist-api-commands", r"/v1/commands/|/mcp\b|tools/call", False),
        ("checklist-api-reads",
         r"/v1/(?:queries|events|projects|workspace|agents)\b|/mcp\b|tools/call", False),
        ("checklist-api-catalog",
         r"\b(?:media_schema|tool_catalog)\b|tools/list|/v1/(?:queries|commands)/|/mcp\b", False),
        ("checklist-api-identity",
         r"/v1/(?:auth|host|browser|owner|sessions|pair|enroll|refresh|reauthenticate)\b|"
         r"\b(?:browser_reader|Gateway)\b", False),
        ("checklist-api-objects",
         r"\b(?:ObjectCommands|object_routes|object_retention)\b|"
         r'/v1/projects/[^"\']*/(?:attachments|uploads|objects)|'
         r"/v1/commands/(?:attachment_|storage_missing_|media_intake_)", False),
        ("checklist-api-backup",
         r"\b(?:BackupWorker|RetentionWorker)\b|"
         r"(?:backup_create|backup_prune|restore_create|restore_preview|backup_retention)", False),
        ("checklist-api-integrations",
         r"/v1/integrations|integration_(?:connect|disconnect|list|status|settings|link|scope|check|provider|writeback)|"
         r"external_item_|tools/list|catalog_scoped", False),
    )
)
LIVE_SERVER_SURFACES = (
    "checklist-store-identity-service", "checklist-store-identity-access",
    "checklist-api-mcp", "checklist-api-commands", "checklist-api-reads",
    "checklist-api-catalog", "checklist-api-identity", "checklist-api-objects",
    "checklist-api-backup", "checklist-api-integrations",
)
LIVE_REGISTRY_SURFACES = (
    "checklist-store-identity-service", "checklist-store-identity-access",
    "checklist-api-mcp", "checklist-api-commands", "checklist-api-reads",
    "checklist-api-catalog",
)
OWNER_TASK_CONTEXT_RE = re.compile(
    r'(?:workflow_read\s*\(\s*&[^,]*owner\.access_token[^)]*"task_context"|'
    r'/v1/queries/task_context[^;]{0,200}owner\.access_token|owner_full_ticket_context)', re.DOTALL,
)
LIVE_SERVER_RE = re.compile(r"\b(?:Assembly::start|Server::start|start_server)\b")
LIVE_REGISTRY_RE = re.compile(
    r"\b(?:server::start|spawn_https|start_https|bind_rustls|from_tcp_rustls)\b"
)
ASYNC_OPERATION_RE = re.compile(
    r'"(?:media_round_delete|task_purge|task_purge_preview|import_commit|backup_create|'
    r'backup_prune|restore_create|restore_preview|operation_wait|operation_get)"|'
    r"/v1/commands/(?:media_round_delete|task_purge|import_commit|backup_create|backup_prune)",
)
INCLUDE_STR_RE = re.compile(r'\binclude_str!\s*\(\s*"([^"]+)"\s*\)')
