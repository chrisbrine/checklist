//! Owned route and authenticated command registration fragment.

use checklist_domain::identity::Permission;
use checklist_store::identity::AgentAction;

pub const WORKER_COMMANDS: &[&str] = &[
    "work_submit",
    "review_request",
    "task_complete",
    "finding_waive",
    "finding_severity_set",
    "release_set_complete",
    "batch_prepare",
    "batch_claim",
    "batch_discard",
    "batch_release",
    "batch_submit",
    "batch_review_record",
    "batch_complete_passing",
    "batch_retriage_remaining",
    "review_draft_submit",
];

pub const REVIEWER_COMMANDS: &[&str] =
    &["review_record", "review_draft_save", "review_evidence_add"];

pub const OWNER_COMMANDS: &[&str] = &[
    "work_submit",
    "review_request",
    "task_complete",
    "finding_waive",
    "finding_severity_set",
    "release_set_complete",
    "review_draft_submit",
];

pub const REVIEW_CONTEXT: &str =
    "/v1/projects/{project_id}/review-requests/{review_request_id}/context";
pub const BATCH_LIST: &str = "/v1/projects/{project_id}/batches";
pub const BATCH_GET: &str = "/v1/projects/{project_id}/batches/{batch_id}";
pub const REVIEW_BATCH_INPUTS: &str = "/v1/queries/review_batch_inputs";
pub const REVIEW_PREPARE: &str = "/v1/commands/review_prepare";

pub fn agent_action(method: &str, review_batch: bool) -> Option<AgentAction> {
    let (method, role) = if let Some(method) =
        REVIEWER_COMMANDS.iter().copied().find(|m| *m == method)
    {
        (method, "reviewer")
    } else {
        let method = WORKER_COMMANDS.iter().copied().find(|m| *m == method)?;
        let role = if method == "batch_review_record"
            || (review_batch && matches!(method, "batch_prepare" | "batch_claim" | "batch_release"))
        {
            "reviewer"
        } else {
            "worker"
        };
        (method, role)
    };
    Some(AgentAction {
        method,
        capability: method,
        role,
        permission: Permission::Write,
    })
}

pub fn decode_command_args(body: &[u8]) -> Result<serde_json::Value, checklist_store::Error> {
    if body.len() > 256 * 1024 {
        return Err(checklist_store::Error::InvalidInput);
    }
    let crate::identity::StrictJson(args) =
        serde_json::from_slice(body).map_err(|_| checklist_store::Error::InvalidInput)?;
    if !args.is_object() {
        return Err(checklist_store::Error::InvalidInput);
    }
    Ok(args)
}
