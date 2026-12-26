pub use crate::catalog_gates::{RULE_CHANGE_GATES, rule_change_marker, rule_change_refusal};
pub use crate::catalog_sets::{ToolSet, tool_set};
use serde_json::{Value, json};

// Compatibility fields from the first catalog are still accepted by MCP, but the
// published catalog omits them (CL-638). Policy previews and review preparation
// have optional freshness guards, too.
pub fn ignored_revision(name: &str, read_only: bool) -> bool {
    (read_only && !matches!(name, "policy_preview" | "review_prepare" | "work_resume"))
        || matches!(
            name,
            "attachment_cleanup_preview"
                | "attachment_read_release"
                | "backup_create"
                | "backup_incomplete_preview"
                | "backup_incomplete_retire"
                | "backup_retention_apply_answer"
                | "import_preview"
                | "message_mentions_prepare"
                | "message_send"
                | "session_attach_task"
                | "wait_notice_prepare"
                | "wait_notice_send"
        )
}

/// The list tools whose MCP default is the compact row projection (CL-639). The store
/// default stays `full`, so owner and HTTP query reads keep their complete rows.
const COMPACT_LISTS: [&str; 3] = ["project_list", "task_list", "triage_list"];

pub fn normalize_read(name: &str, args: &mut Value) {
    let Some(fields) = args.as_object_mut() else {
        return;
    };
    if name != "command_status" {
        fields.remove("command_id");
    }
    if ignored_revision(name, true) {
        fields.remove("expected_revision");
    }
    if COMPACT_LISTS.contains(&name) && !fields.contains_key("detail_level") {
        fields.insert("detail_level".into(), json!("compact"));
    }
}

/// Whether a call's `field` is accepted and ignored, so the published schema omits it.
pub fn ignored_field(name: &str, read_only: bool, field: &str) -> bool {
    match field {
        "command_id" => read_only && name != "command_status",
        "expected_revision" => ignored_revision(name, read_only),
        _ => false,
    }
}

pub fn publish_input_contract(name: &str, read_only: bool, definition: &mut Value) {
    let schema = &mut definition["inputSchema"];
    let properties = schema["properties"].as_object_mut().unwrap();
    properties.retain(|field, _| !ignored_field(name, read_only, field));
    let required = schema["required"].as_array_mut().unwrap();
    required.retain(|field| {
        !field
            .as_str()
            .is_some_and(|f| ignored_field(name, read_only, f))
    });
    for field in required_fields(name) {
        if !required.iter().any(|existing| existing == *field) {
            required.push(json!(field));
        }
    }
    if let Some(rule) = input_rule(name) {
        definition["description"] = json!(format!(
            "{} {rule}",
            definition["description"].as_str().unwrap()
        ));
    }
    crate::catalog_gates::mark_rule_gate(name, definition);
    crate::catalog_sets::label_description(name, definition);
}

fn input_rule(name: &str) -> Option<&'static str> {
    match name {
        "agent_resolve" => Some("Give exactly one of name or agent_profile_id."),
        "attachment_add" => Some(
            "For a staged upload, send staged_upload, name and expected_sha256. A native broker can instead stage path or source.",
        ),
        "epic_edit" => Some("Give epic_id or its alias group_id."),
        "group_membership" => Some("Give group_id and task_id."),
        "history_list" => Some(
            "Give exactly one of task_id, triage_id, epic_id, conversation_id or entity (project or backup).",
        ),
        "human_request_create" => {
            Some("Give at least one question or file request. Omit title to use Needs your input.")
        }
        "policy_apply" => Some("Give policy, or proposal_id with digest."),
        "storage_missing_settle" => {
            Some("authority_record_id is accepted only for family source_capture.")
        }
        "task_get" => Some("Give task_id or key."),
        "task_link" => Some(
            "Give task_id and its revision. Add requires relation and target_task_id. Remove requires relation_id or the relation and target_task_id pair.",
        ),
        "triage_edit" => Some("Give triage_id or its alias group_id."),
        _ => workflow_input_rule(name),
    }
}

fn workflow_input_rule(name: &str) -> Option<&'static str> {
    match name {
        "changes_list" => Some(
            "Give task_id or triage_id with project_id, or use scope=my_work (project_id optional).",
        ),
        "task_find_related" => {
            Some("Give at least one of title, body, acceptance, keywords, paths, keys, or task_id.")
        }
        "wait_notice_prepare" => Some("Give exactly one of source_task_id or source_triage_id."),
        "work_handoff_prepare" => Some("Give exactly one of task_id or triage_id."),
        "work_reservations_preview" => Some("Give proposals or triage_id."),
        "work_resume" => Some("Give exactly one of task_id or triage_id."),
        "work_wait_record" => Some(
            "action=register needs a waiter (waiting_task_id or waiter_session_id), one target (target_task_id, target_triage_id or target_session_id), reason, responsible_party and release_event; update, withdraw and release need wait_id and expected_revision.",
        ),
        _ => None,
    }
}

fn required_fields(name: &str) -> &'static [&'static str] {
    REQUIRED_FIELDS
        .iter()
        .find_map(|(tools, fields)| tools.contains(&name).then_some(*fields))
        .unwrap_or_default()
}

const REQUIRED_FIELDS: &[(&[&str], &[&str])] = &[
    (&["agent_message_send"], &["recipient_target", "body"]),
    (
        &["archive_storage_settings"],
        &["archive_storage", "settings_revision", "expected_revision"],
    ),
    (
        &[
            "attachment_add",
            "attachment_cleanup_preview",
            "work_health_get",
            "session_attach_task",
        ],
        &["task_id"],
    ),
    (&["attachment_read_release"], &["read_hold_id"]),
    (&["attachment_update"], &["attachment_id"]),
    (&["batch_get"], &["batch_id"]),
    (&["batch_claim", "batch_complete_passing"], &["batch_id"]),
    (
        &["batch_prepare"],
        &["triage_id", "expected_revision", "phase", "tasks"],
    ),
    (&["batch_release"], &["batch_id", "members", "reason"]),
    (
        &["batch_review_record", "batch_submit"],
        &["batch_id", "members"],
    ),
    (&["batch_retriage_remaining"], &["batch_id"]),
    (
        &["cleanup_job_cancel", "cleanup_job_retry"],
        &["cleanup_job_id", "expected_revision"],
    ),
    (&["cleanup_job_get"], &["cleanup_job_id"]),
    (&["cleanup_job_list"], &["task_id"]),
    (
        &["direction_waive"],
        &["message_id", "expected_revision", "reason"],
    ),
    (
        &[
            "epic_create",
            "status_create",
            "tag_create",
            "triage_create",
        ],
        &["name"],
    ),
    (&["epic_edit", "triage_edit"], &["expected_revision"]),
    (
        &["finding_severity_set"],
        &["finding_id", "expected_revision", "reason", "severity"],
    ),
    (
        &["finding_waive"],
        &["finding_id", "expected_revision", "reason"],
    ),
    (
        &["group_membership"],
        &["group_id", "task_id", "expected_revision"],
    ),
    (&["human_request_create"], &["task_id"]),
    (
        &["human_request_cancel", "human_request_snooze"],
        &["request_id", "expected_revision"],
    ),
    (
        &["human_request_revise"],
        &["request_id", "expected_revision", "patch"],
    ),
    (&["import_receipt_get"], &["receipt_id"]),
    (&["import_rollback"], &["receipt_id", "expected_revision"]),
    (&["message_ack"], &["delivery_id"]),
    (&["message_send"], &["body"]),
    (&["policy_propose", "policy_preview"], &["policy"]),
    (
        &["policy_acknowledge"],
        &["attempt_id", "claim_token", "reason"],
    ),
    (
        &[
            "policy_apply",
            "project_archive",
            "project_edit",
            "project_settings_save",
        ],
        &["expected_revision"],
    ),
    (
        &["project_icon_clear", "project_icon_import"],
        &["expected_revision"],
    ),
    (&["relation_import"], &["expected_revision"]),
    (&["release_set_complete"], &["release_set"]),
    (
        &["review_record", "review_draft_save"],
        &[
            "attempt_id",
            "claim_token",
            "review_request_id",
            "target_manifest_id",
            "gate",
            "verdict",
        ],
    ),
    (
        &["status_edit", "status_retire"],
        &["status_id", "expected_revision"],
    ),
    (
        &["tag_edit", "tag_retire"],
        &["tag_id", "expected_revision"],
    ),
    (&["task_archive"], &["task_id", "expected_revision"]),
    (&["task_edit"], &["task_id", "expected_revision", "patch"]),
    (
        &["task_complete"],
        &["task_id", "expected_revision", "current_manifest_id"],
    ),
    (&["task_link"], &["task_id", "expected_revision"]),
    (&["task_transition"], &["task_id", "expected_revision"]),
    (&["review_draft_submit"], &["attempt_id"]),
    (
        &["review_evidence_add"],
        &["attempt_id", "claim_token", "title", "body"],
    ),
    (
        &["review_request"],
        &["task_id", "expected_revision", "target_manifest_id", "gate"],
    ),
    (
        &[
            "triage_overview",
            "triage_parallel_suggest",
            "triage_outcome",
        ],
        &["triage_id"],
    ),
    (&["wait_notice_prepare"], &["event_kind"]),
    (&["wait_notice_send"], &["notice_plan_id"]),
    (&["work_wait_record"], &["action"]),
    (&["work_impact_preview"], &["paths"]),
    (&["work_claim"], &["task_id", "expected_revision"]),
    (
        &["work_health_respond"],
        &["request_id", "task_id", "expected_revision"],
    ),
    // action and reason are needed only when there is an attempt to recover;
    // the published work_recover description says when.
    (&["work_recover"], &["task_id", "expected_revision"]),
    (
        &["work_checkpoint"],
        &["attempt_id", "claim_token", "progress"],
    ),
    (&["work_scope_adjust"], &["attempt_id", "claim_token"]),
    (&["work_release"], &["attempt_id", "claim_token", "reason"]),
    (
        &["work_delegate"],
        &["attempt_id", "claim_token", "child_session_id"],
    ),
    (&["work_child_accept"], &["delegation_id"]),
    (
        &["work_handoff_offer"],
        &["attempt_id", "claim_token", "target_session_id", "summary"],
    ),
    (&["work_handoff_accept"], &["offer_id"]),
    (&["work_submit"], &["attempt_id", "claim_token"]),
    (
        &["work_takeover"],
        &["task_id", "expected_revision", "reason"],
    ),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_list_reads_default_to_compact_rows_and_keep_an_explicit_level() {
        for name in COMPACT_LISTS {
            let mut omitted = json!({"project_id":"p","fields":["title"]});
            normalize_read(name, &mut omitted);
            assert_eq!(omitted["detail_level"], "compact", "{name}");
            let mut full = json!({"detail_level":"full"});
            normalize_read(name, &mut full);
            assert_eq!(full, json!({"detail_level":"full"}), "{name}");
        }
        let mut other = json!({"project_id":"p"});
        normalize_read("epic_list", &mut other);
        assert_eq!(other, json!({"project_id":"p"}));
    }
}
