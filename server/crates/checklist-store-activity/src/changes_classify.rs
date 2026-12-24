//! Event-kind to semantic-category mapping and delta summaries for `changes_list` (CL-642).

use serde_json::{Value, json};

/// Semantic change category exposed by `changes_list`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeCategory {
    Ownership,
    Direction,
    Answer,
    Blocker,
    Outcome,
    Evidence,
    Membership,
    Note,
    LowValueEdit,
}

impl ChangeCategory {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ownership => "ownership",
            Self::Direction => "direction",
            Self::Answer => "answer",
            Self::Blocker => "blocker",
            Self::Outcome => "outcome",
            Self::Evidence => "evidence",
            Self::Membership => "membership",
            Self::Note => "note",
            Self::LowValueEdit => "low_value_edit",
        }
    }

    pub fn actionable(self) -> bool {
        !matches!(self, Self::LowValueEdit | Self::Note)
    }
}

pub fn classify_kind(kind: &str, payload: &Value) -> Option<ChangeCategory> {
    classify_work_kind(kind, payload).or_else(|| classify_record_kind(kind))
}

fn classify_work_kind(kind: &str, payload: &Value) -> Option<ChangeCategory> {
    Some(match kind {
        "work_claimed"
        | "work_taken_over"
        | "work_released"
        | "work_released_native_closure"
        | "work_released_owner_disconnect"
        | "work_delegate"
        | "work_delegated"
        | "work_child_accept"
        | "work_child_accepted"
        | "work_handoff_offer"
        | "work_handoff_offered"
        | "work_handoff_accept"
        | "work_handoff_accepted"
        | "work_handoff_withdrawn"
        | "work_recovered"
        | "claim_revoked"
        | "work_scopes_adjusted"
        | "session_claims_released"
        | "triage_orchestration_start"
        | "triage_orchestration_started"
        | "triage_orchestration_takeover"
        | "triage_orchestration_taken_over"
        | "triage_orchestration_resume"
        | "triage_orchestration_resumed"
        | "triage_orchestration_finish"
        | "triage_orchestration_finished"
        | "triage_orchestration_rebound"
        | "triage_orchestration_recovery_required"
        | "triage_orchestration_fenced" => ChangeCategory::Ownership,
        "direction_waived"
        | "direction_addressed"
        | "policy_updated"
        | "policy_applied"
        | "policy_acknowledged"
        | "project_settings_saved"
        | "project_updated"
        | "project_edited" => ChangeCategory::Direction,
        "human_request_created"
        | "human_request_revised"
        | "human_request_answered"
        | "human_request_canceled"
        | "human_request_snoozed"
        | "human_request_visibility_changed" => ChangeCategory::Answer,
        "relation_added"
        | "relation_removed"
        | "task_transitioned"
        | "work_health_alert"
        | "work_health_changed"
        | "work_health_request_changed"
        | "work_health_responded"
        | "coordination_wait_registered"
        | "coordination_wait_updated"
        | "coordination_wait_withdrawn"
        | "coordination_wait_released" => ChangeCategory::Blocker,
        "work_checkpoint" => classify_checkpoint(payload),
        _ => return None,
    })
}

fn classify_record_kind(kind: &str) -> Option<ChangeCategory> {
    Some(match kind {
        "work_submitted"
        | "review_requested"
        | "review_recorded"
        | "review_reject"
        | "review_returned_to_implementation"
        | "human_approval_pass"
        | "human_approval_reject"
        | "review_batch_recorded"
        | "finding_severity_changed"
        | "finding_severity_set"
        | "finding_waived"
        | "task_completed"
        | "task_archive"
        | "task_archived"
        | "task_unarchive"
        | "task_unarchived"
        | "task_trash"
        | "task_trashed"
        | "task_restore"
        | "task_restored"
        | "media_round_published"
        | "media_decision_recorded" => ChangeCategory::Outcome,
        "attachment_added"
        | "attachment_updated"
        | "review_evidence_added"
        | "source_capture_registered"
        | "source_execution_completed" => ChangeCategory::Evidence,
        "task_created"
        | "triage_member_added"
        | "triage_member_removed"
        | "triage_member_exited"
        | "task_left_triage"
        | "triage_membership_added"
        | "triage_membership_removed"
        | "triage_membership_moved"
        | "triage_return_recorded"
        | "epic_membership_changed" => ChangeCategory::Membership,
        "task_edited" | "triage_member_updated" | "triage_orchestration_checkpoint" => {
            ChangeCategory::LowValueEdit
        }
        _ => return None,
    })
}

pub fn is_meaningful_project_event(kind: &str) -> bool {
    matches!(
        kind,
        "policy_updated"
            | "policy_applied"
            | "project_settings_saved"
            | "project_updated"
            | "project_edited"
            | "project_archived"
    )
}

fn classify_checkpoint(payload: &Value) -> ChangeCategory {
    let has_wait = payload["waiting_for_resource"]
        .as_str()
        .is_some_and(|w| !w.trim().is_empty())
        || payload["waits"].as_array().is_some_and(|a| !a.is_empty())
        || payload["open_issues"]
            .as_array()
            .is_some_and(|a| !a.is_empty());
    if has_wait {
        ChangeCategory::Blocker
    } else {
        ChangeCategory::LowValueEdit
    }
}

pub fn summarize_delta(items: &[Value]) -> Value {
    let new_directions: Vec<Value> = items
        .iter()
        .filter(|i| i["category"] == "direction")
        .cloned()
        .collect();
    let policy_changed = items.iter().any(|i| {
        matches!(
            i["kind"].as_str(),
            Some("policy_updated" | "policy_applied" | "project_settings_saved")
        )
    });
    let work_control_changed = items
        .iter()
        .any(|i| i["category"] == "ownership" || i["kind"] == "task_transitioned");
    let answers: Vec<Value> = items
        .iter()
        .filter(|i| i["category"] == "answer")
        .cloned()
        .collect();
    json!({
        "count": items.len(),
        "has_changes": !items.is_empty(),
        "new_directions": new_directions,
        "policy_changed": policy_changed,
        "work_control_changed": work_control_changed,
        "request_updates": answers,
        "meaningful_changes": items
    })
}
