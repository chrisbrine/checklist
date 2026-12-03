use super::super::Result;
use super::{Fields, Projection, filter, verify_immutable_bases};
use serde_json::Value;

pub(in super::super) fn event(kind: &str, value: &mut Value) -> Result<bool> {
    use std::{collections::BTreeSet, sync::OnceLock};
    static LITERALS: OnceLock<BTreeSet<&str>> = OnceLock::new();
    let rules = event_action(kind).or_else(|| {
        LITERALS
            .get_or_init(|| {
                include_str!("../event-kinds.txt")
                    .split_ascii_whitespace()
                    .collect()
            })
            .contains(kind)
            .then_some(Fields::Known)
    });
    if let Some(rules) = rules
        && value.is_object()
    {
        verify_immutable_bases(value)?;
        return Ok(filter(value, Projection::Event, rules));
    }
    *value = serde_json::json!({"result_redacted":true,"reason":"unrecognized_event_variant"});
    Ok(true)
}

fn event_action(kind: &str) -> Option<Fields> {
    // These are the emitted strings from Swift's validated actions or verdicts.
    // A shared prefix alone says nothing about the variant's body.
    let fields: &'static [&'static str] = match kind {
        "media_bulk_prepare" | "media_bulk_apply" => &[],
        "human_approval_pass" | "human_approval_reject" => {
            &["review_id", "manifest_id", "attachment_id"]
        }
        "finding_resolved" | "finding_rejected" => &["finding_id", "resolution_id", "review_id"],
        "message_acknowledged" | "message_addressed" | "message_reaction" => &["reaction"],
        "epic_member_add" | "epic_member_remove" | "epic_member_move" => {
            &["task_id", "from_epic_id"]
        }
        "task_archive" | "task_unarchive" | "task_trash" | "task_restore" => &["origin", "reason"],
        "triage_orchestration_start"
        | "triage_orchestration_checkpoint"
        | "triage_orchestration_finish"
        | "triage_orchestration_takeover"
        | "triage_orchestration_resume" => &[
            "orchestration",
            "member_claims_unchanged",
            "memberships_unchanged",
            "plan",
        ],
        "triage_orchestration_rebound" | "triage_orchestration_taken_over" => &[
            "orchestration",
            "member_claims_unchanged",
            "memberships_unchanged",
        ],
        _ => review_event_fields(kind)?,
    };
    Some(Fields::Exact(fields))
}

fn review_event_fields(kind: &str) -> Option<&'static [&'static str]> {
    const REVIEW: &[&str] = &[
        "review_id",
        "review_request_id",
        "manifest_id",
        "reviewer",
        "submitted_draft",
    ];
    Some(match kind {
        "review_pass" | "review_reject" => REVIEW,
        "review_blocked" => &[
            "review_id",
            "review_request_id",
            "manifest_id",
            "reviewer",
            "submitted_draft",
            "blocked_on",
            "reason",
        ],
        "review_evidence_missing" => &[
            "review_id",
            "review_request_id",
            "manifest_id",
            "reviewer",
            "submitted_draft",
            "reason",
        ],
        "review_not_run" => &[
            "review_id",
            "review_request_id",
            "manifest_id",
            "reviewer",
            "submitted_draft",
            "reason",
            "check",
        ],
        _ => return None,
    })
}
