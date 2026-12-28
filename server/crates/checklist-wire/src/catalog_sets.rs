//! The tool sets of the published catalog (CL-638). Every tool belongs to one small set
//! for a kind of job. Its description starts with the set label, so a client that searches
//! tool descriptions finds the set, and an agent sees which tools its job needs. The
//! catalog itself stays complete: a host that needs every authorized typed command still
//! lists all of them, and each call is checked against the caller's grants.

use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolSet {
    /// Routine ticket work: read, claim, checkpoint, submit, notes, attachments, operations.
    Work,
    /// Triages, batches, assignment, transitions, completion, delegation and handoffs.
    Coordination,
    /// Independent review, verdicts and findings.
    Review,
    /// Project settings, rules, taxonomy, storage, backups, imports and media rounds.
    Admin,
}

impl ToolSet {
    pub const ALL: [Self; 4] = [Self::Work, Self::Coordination, Self::Review, Self::Admin];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Work => "Work",
            Self::Coordination => "Coordination",
            Self::Review => "Review",
            Self::Admin => "Admin",
        }
    }

    /// The tool names of the set, sorted. Broker-local tools are included.
    pub const fn tools(self) -> &'static [&'static str] {
        match self {
            Self::Work => WORK,
            Self::Coordination => COORDINATION,
            Self::Review => REVIEW,
            Self::Admin => ADMIN,
        }
    }
}

/// The set of a published tool, or `None` for a tool outside the agent catalog.
pub fn tool_set(name: &str) -> Option<ToolSet> {
    ToolSet::ALL
        .into_iter()
        .find(|set| set.tools().binary_search(&name).is_ok())
}

/// Start a published description with the tool's set label, as in `Review: Record ...`.
pub(crate) fn label_description(name: &str, definition: &mut Value) {
    if let (Some(set), Some(text)) = (tool_set(name), definition["description"].as_str()) {
        definition["description"] = json!(format!("{}: {text}", set.label()));
    }
}

const WORK: &[&str] = &[
    "attachment_add",
    "attachment_list",
    "attachment_read",
    "attachment_read_release",
    "attachment_update",
    "changes_list",
    "command_status",
    "external_item_get",
    "external_item_link",
    "external_item_unlink",
    "history_list",
    "human_request_cancel",
    "human_request_create",
    "human_request_get",
    "human_request_revise",
    "human_request_snooze",
    "integration_check_start",
    "integration_list",
    "integration_status",
    "message_ack",
    "message_delivery_list",
    "message_mentions_prepare",
    "message_send",
    "my_work",
    "operation_get",
    "operation_wait",
    "policy_acknowledge",
    "project_list",
    "project_resolve",
    "service_info",
    "session_attach_task",
    "session_inbox",
    "session_update",
    "task_context",
    "task_create",
    "task_edit",
    "task_find_related",
    "task_get",
    "task_list",
    "work_checkpoint",
    "work_claim",
    "work_health_respond",
    "work_impact_preview",
    "work_release",
    "work_resume",
    "work_scope_adjust",
    "work_source_capture",
    "work_submit",
    "work_submit_prepare",
    "work_takeover",
    "work_validate",
];

const COORDINATION: &[&str] = &[
    "batch_claim",
    "batch_complete_passing",
    "batch_discard",
    "batch_get",
    "batch_list",
    "batch_prepare",
    "batch_release",
    "batch_retriage_remaining",
    "batch_submit",
    "codex_thread_start",
    "direction_waive",
    "epic_create",
    "epic_delete",
    "epic_edit",
    "epic_list",
    "group_membership",
    "orchestrator_designation_apply_answer",
    "relation_list",
    "release_set_complete",
    "review_request",
    "session_list",
    "task_archive",
    "task_bulk_edit",
    "task_bulk_undo",
    "task_complete",
    "task_link",
    "task_transition",
    "taxonomy_get",
    "triage_create",
    "triage_edit",
    "triage_list",
    "triage_orchestrate",
    "triage_outcome",
    "triage_overview",
    "triage_parallel_suggest",
    "triage_transition",
    "wait_notice_prepare",
    "wait_notice_send",
    "work_child_accept",
    "work_delegate",
    "work_handoff",
    "work_handoff_accept",
    "work_handoff_offer",
    "work_handoff_prepare",
    "work_health_get",
    "work_recover",
    "work_reservations_preview",
    "work_wait_list",
    "work_wait_record",
];

const REVIEW: &[&str] = &[
    "batch_review_record",
    "finding_severity_set",
    "finding_waive",
    "review_batch_inputs",
    "review_context",
    "review_draft_save",
    "review_draft_submit",
    "review_evidence_add",
    "review_prepare",
    "review_prepare_assessment",
    "review_record",
    "source_execution_get",
];

const ADMIN: &[&str] = &[
    "archive_storage_settings",
    "attachment_cleanup_preview",
    "attachment_missing_list",
    "attachment_missing_settle",
    "backup_create",
    "backup_incomplete_preview",
    "backup_incomplete_retire",
    "backup_retention_apply_answer",
    "backup_retention_status",
    "cleanup_job_cancel",
    "cleanup_job_get",
    "cleanup_job_list",
    "cleanup_job_retry",
    "diagnostics_summary",
    "import_commit",
    "import_preview",
    "import_receipt_get",
    "import_rollback",
    "integration_connect",
    "integration_connection_edit",
    "integration_disconnect",
    "integration_link_create",
    "integration_link_edit",
    "integration_link_preview",
    "integration_link_remove",
    "integration_providers",
    "integration_scopes_list",
    "integration_settings_save",
    "integration_writeback_done",
    "media_decision_list",
    "media_follow_up_record",
    "media_intake_capture",
    "media_intake_confirm",
    "media_intake_get",
    "media_intake_preview",
    "media_intake_revise",
    "media_item_link_task",
    "media_rework_create",
    "media_rework_preview",
    "media_round_archive",
    "media_round_cancel",
    "media_round_create",
    "media_round_delete",
    "media_round_deletion_get",
    "media_round_finish",
    "media_round_get",
    "media_round_link_task",
    "media_round_list",
    "media_round_publish",
    "media_round_successor",
    "media_suggest",
    "media_type_adopt",
    "media_type_adopt_starter",
    "media_type_create",
    "media_type_get",
    "media_type_list",
    "media_type_restore",
    "media_type_retire",
    "media_type_revise",
    "policy_apply",
    "policy_get",
    "policy_preview",
    "policy_propose",
    "project_archive",
    "project_create",
    "project_edit",
    "project_icon_clear",
    "project_icon_import",
    "project_settings_get",
    "project_settings_save",
    "project_workspace_bind",
    "relation_import",
    "status_create",
    "status_edit",
    "status_retire",
    "storage_missing_list",
    "storage_missing_settle",
    "tag_create",
    "tag_edit",
    "tag_retire",
    "ticket_cleanup_receipts",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_tool_is_in_exactly_one_sorted_set() {
        let mut seen = std::collections::BTreeSet::new();
        let members = ToolSet::ALL
            .into_iter()
            .flat_map(|set| set.tools().iter().map(move |name| (set, *name)));
        for (set, name) in members {
            assert!(seen.insert(name), "{name} is in two sets");
            assert_eq!(tool_set(name), Some(set));
        }
        assert!(ToolSet::ALL.iter().all(|set| set.tools().is_sorted()));
        assert_eq!(tool_set("owner_only_tool"), None);
    }

    #[test]
    fn labels_lead_the_description_once() {
        let mut definition = json!({"description":"Record a verdict."});
        label_description("review_record", &mut definition);
        assert_eq!(definition["description"], "Review: Record a verdict.");
        let mut unknown = json!({"description":"Unchanged."});
        label_description("agent_resolve", &mut unknown);
        assert_eq!(unknown["description"], "Unchanged.");
    }
}
