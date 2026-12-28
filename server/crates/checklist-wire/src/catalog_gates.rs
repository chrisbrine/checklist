//! Published commands that the service refuses for an agent while the owner limits the
//! project to app-only changes (`agent_rule_changes = owner_only`), each with the code of
//! that refusal (CL-638). The catalog appends the marker to each listed description, so
//! the descriptions, the session instructions and the tests read this one list. The
//! gates themselves live in the store crates; the registry tests drive a sample of them
//! and fail when a gate appears in a source file that this list does not account for.

use serde_json::{Value, json};

const HUMAN: &str = "HUMAN_CHANNEL_REQUIRED";
const FORBIDDEN: &str = "FORBIDDEN";
const POLICY: &str = "POLICY_DENIED";

/// Each gated tool, sorted by name, with its refusal code.
pub const RULE_CHANGE_GATES: &[(&str, &str)] = &[
    ("archive_storage_settings", HUMAN),
    ("attachment_cleanup_preview", HUMAN),
    ("attachment_missing_settle", HUMAN),
    ("attachment_update", HUMAN),
    ("backup_create", FORBIDDEN),
    ("backup_incomplete_preview", FORBIDDEN),
    ("backup_incomplete_retire", FORBIDDEN),
    ("cleanup_job_cancel", HUMAN),
    ("cleanup_job_get", FORBIDDEN),
    ("cleanup_job_list", FORBIDDEN),
    ("cleanup_job_retry", HUMAN),
    ("diagnostics_summary", FORBIDDEN),
    ("direction_waive", FORBIDDEN),
    ("epic_delete", HUMAN),
    ("finding_waive", POLICY),
    ("human_request_snooze", FORBIDDEN),
    ("import_commit", FORBIDDEN),
    ("import_preview", FORBIDDEN),
    ("import_receipt_get", FORBIDDEN),
    ("import_rollback", FORBIDDEN),
    ("integration_link_create", HUMAN),
    ("integration_link_edit", HUMAN),
    ("integration_link_preview", HUMAN),
    ("integration_link_remove", HUMAN),
    ("integration_writeback_done", HUMAN),
    ("media_item_link_task", HUMAN),
    ("media_rework_create", HUMAN),
    ("media_round_archive", HUMAN),
    ("media_round_cancel", HUMAN),
    ("media_round_create", HUMAN),
    ("media_round_delete", HUMAN),
    ("media_round_finish", HUMAN),
    ("media_round_link_task", HUMAN),
    ("media_round_publish", HUMAN),
    ("media_round_successor", HUMAN),
    ("media_type_adopt", HUMAN),
    ("media_type_adopt_starter", HUMAN),
    ("media_type_create", HUMAN),
    ("media_type_restore", HUMAN),
    ("media_type_retire", HUMAN),
    ("media_type_revise", HUMAN),
    ("policy_apply", HUMAN),
    ("project_archive", HUMAN),
    ("project_edit", HUMAN),
    ("project_icon_clear", HUMAN),
    ("project_icon_import", HUMAN),
    ("project_settings_save", HUMAN),
    ("relation_import", HUMAN),
    ("status_create", HUMAN),
    ("status_edit", HUMAN),
    ("status_retire", HUMAN),
    ("storage_missing_settle", HUMAN),
    ("tag_create", HUMAN),
    ("tag_edit", HUMAN),
    ("tag_retire", HUMAN),
    ("task_archive", HUMAN),
    ("task_bulk_edit", POLICY),
    ("task_bulk_undo", POLICY),
    ("work_recover", POLICY),
];

/// A bulk command refuses an archive row with the code on that row, and its apply then
/// fails with `BULK_CONFLICT`.
const ROW: &str = " on the row; apply returns BULK_CONFLICT";

/// A gate that covers only part of a command names that part, and any per-row result.
const PARTIAL: &[(&str, &str, &str)] = &[
    ("task_bulk_edit", "Archive rows need", ROW),
    ("task_bulk_undo", "Undoing archive rows needs", ROW),
];

/// The refusal code of a gated command, or `None` for a command without this gate.
pub fn rule_change_refusal(name: &str) -> Option<&'static str> {
    RULE_CHANGE_GATES
        .binary_search_by_key(&name, |(tool, _)| tool)
        .ok()
        .map(|index| RULE_CHANGE_GATES[index].1)
}

/// The marker sentence of a gated command, as in `Needs agent_rule_changes (else FORBIDDEN).`
pub fn rule_change_marker(name: &str) -> Option<String> {
    let code = rule_change_refusal(name)?;
    let (subject, scope) = PARTIAL
        .iter()
        .find_map(|(tool, subject, scope)| (*tool == name).then_some((*subject, *scope)))
        .unwrap_or(("Needs", ""));
    Some(format!(
        "{subject} agent_rule_changes (else {code}{scope})."
    ))
}

/// Append the marker of a gated command to its published description.
pub(crate) fn mark_rule_gate(name: &str, definition: &mut Value) {
    if let (Some(marker), Some(text)) =
        (rule_change_marker(name), definition["description"].as_str())
    {
        definition["description"] = json!(format!("{text} {marker}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gates_are_sorted_unique_and_name_a_known_refusal() {
        assert!(
            RULE_CHANGE_GATES
                .windows(2)
                .all(|pair| pair[0].0 < pair[1].0)
        );
        assert!(
            RULE_CHANGE_GATES
                .iter()
                .all(|(_, code)| [HUMAN, FORBIDDEN, POLICY].contains(code))
        );
        assert!(
            PARTIAL
                .iter()
                .all(|(tool, _, _)| rule_change_refusal(tool).is_some())
        );
        assert_eq!(rule_change_refusal("task_get"), None);
    }

    #[test]
    fn markers_name_the_refusal_and_any_partial_scope() {
        assert_eq!(
            rule_change_marker("backup_create").as_deref(),
            Some("Needs agent_rule_changes (else FORBIDDEN).")
        );
        assert_eq!(
            rule_change_marker("task_bulk_undo").as_deref(),
            Some(
                "Undoing archive rows needs agent_rule_changes (else POLICY_DENIED on the row; \
                 apply returns BULK_CONFLICT)."
            )
        );
        let mut definition = json!({"description":"Admin: Set a tag."});
        mark_rule_gate("tag_create", &mut definition);
        assert_eq!(
            definition["description"],
            "Admin: Set a tag. Needs agent_rule_changes (else HUMAN_CHANNEL_REQUIRED)."
        );
    }
}
