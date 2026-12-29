package enum AgentCapabilities {
    package static let full = ["full"]

    package static func accepts(_ capabilities: [String]) -> Bool {
        if capabilities == full { return true }
        let unique = Set(capabilities)
        return unique.count == capabilities.count && unique.isSubset(of: catalog)
    }

    // Explicit approval uses the server's agent catalog and typed agent actions.
    // Full resolves on the server against current actions.
    package static let catalog: Set<String> = [
        "archive_storage_settings", "attachment_add",
        "attachment_cleanup_preview", "attachment_list", "attachment_missing_list",
        "attachment_missing_settle", "attachment_read", "attachment_read_release",
        "attachment_update", "backup_create", "backup_incomplete_preview",
        "backup_incomplete_retire", "backup_retention_apply_answer", "backup_retention_status",
        "batch_claim", "batch_complete_passing", "batch_discard",
        "batch_get", "batch_list", "batch_prepare",
        "batch_release", "batch_retriage_remaining", "batch_review_record",
        "batch_submit", "changes_list", "cleanup_job_cancel", "cleanup_job_get",
        "cleanup_job_list", "cleanup_job_retry", "codex_thread_start",
        "diagnostics_summary", "direction_waive", "epic_create",
        "epic_delete", "epic_edit", "epic_list",
        "finding_severity_set", "finding_waive", "group_membership",
        "history_list", "human_request_cancel", "human_request_create",
        "human_request_revise", "human_request_snooze", "import_commit",
        "import_preview", "import_receipt_get", "import_rollback",
        "media_decision_list", "media_follow_up_record", "media_intake_capture",
        "media_intake_confirm", "media_intake_get", "media_intake_preview",
        "media_intake_revise", "media_item_link_task", "media_rework_create",
        "media_rework_preview", "media_round_archive", "media_round_cancel",
        "media_round_create", "media_round_delete", "media_round_deletion_get",
        "media_round_finish", "media_round_get", "media_round_link_task",
        "media_round_list", "media_round_publish", "media_round_successor",
        "media_suggest", "media_type_adopt", "media_type_adopt_starter",
        "media_type_create", "media_type_get", "media_type_list",
        "media_type_restore", "media_type_retire", "media_type_revise",
        "message_ack", "message_delivery_list", "message_mentions_prepare",
        "message_send", "my_work", "orchestrator_designation_apply_answer", "policy_acknowledge",
        "policy_apply", "policy_get", "policy_preview",
        "policy_propose", "project_archive", "project_create", "project_edit",
        "project_icon_clear", "project_icon_import", "project_list",
        "project_resolve", "project_settings_save", "relation_import",
        "relation_list", "release_set_complete", "review_batch_inputs",
        "review_context", "review_draft_save", "review_draft_submit",
        "review_evidence_add", "review_prepare", "review_record",
        "review_request", "session_attach_task", "session_inbox",
        "session_list", "session_update", "settings_read",
        "source_execution_get", "status_create", "status_edit",
        "status_retire", "storage_missing_list", "storage_missing_settle",
        "tag_create", "tag_edit", "tag_retire",
        "task_archive", "task_bulk_edit", "task_bulk_undo",
        "task_complete", "task_context", "task_create",
        "task_edit", "task_get", "task_link",
        "task_list", "task_transition", "taxonomy_get",
        "ticket_cleanup_receipts", "triage_create", "triage_edit",
        "triage_list", "triage_orchestrate", "triage_transition",
        "work_checkpoint", "work_child_accept", "work_claim",
        "work_delegate", "work_handoff", "work_handoff_accept", "work_handoff_offer",
        "work_health_get", "work_health_respond", "work_recover",
        "work_release", "work_resume", "work_scope_adjust", "work_submit",
        "work_submit_prepare", "work_takeover", "work_validate",
    ]
}
