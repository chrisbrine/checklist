//! Read-only recovery summary for a ticket or Triage after interruption (`work_resume`, CL-645).

mod state;
mod ticket;
mod ticket_queries;
mod triage;

use checklist_domain::identity::identifier_valid;
use checklist_store_core::Identity;
use checklist_store_projects::ReadError;
use serde_json::{Value, json};
use sqlx::PgConnection;

/// Verified caller identity for a read-only `work_resume` snapshot.
#[derive(Clone, Copy)]
pub struct ResumeCaller<'a> {
    pub session_id: &'a str,
    pub generation: i64,
    pub authority_epoch: i64,
    pub identity: Identity,
    pub owner: bool,
}

/// Resolved target parameters for `work_resume`.
#[derive(Clone, Copy, Debug)]
pub struct ResumeQuery<'a> {
    pub project_id: &'a str,
    pub task_id: Option<&'a str>,
    pub triage_id: Option<&'a str>,
    pub attempt_id: Option<&'a str>,
    pub expected_revision: Option<i64>,
    pub expected_policy_revision: Option<i64>,
}

impl<'a> ResumeQuery<'a> {
    pub fn from_args(project_id: &'a str, args: &'a Value) -> Self {
        Self {
            project_id,
            task_id: args["task_id"].as_str(),
            triage_id: args["triage_id"].as_str(),
            attempt_id: args["attempt_id"].as_str(),
            expected_revision: args["expected_revision"].as_i64(),
            expected_policy_revision: args["expected_policy_revision"].as_i64(),
        }
    }
}

/// Build the read-only `work_resume` summary for either one ticket or one Triage.
/// Never claims, takes over, launches, acknowledges deliveries, or mutates state.
pub async fn read_work_resume(
    db: &mut PgConnection,
    caller: ResumeCaller<'_>,
    query: ResumeQuery<'_>,
) -> Result<Value, ReadError> {
    validate_resume_query(&query)?;
    if let Some(task_id) = query.task_id {
        return ticket::read_ticket_resume(db, caller, query, task_id).await;
    }
    let triage_id = query
        .triage_id
        .ok_or_else(|| invalid("triage_id", "required"))?;
    triage::read_triage_resume(db, caller, query, triage_id).await
}

fn validate_resume_query(query: &ResumeQuery<'_>) -> Result<(), ReadError> {
    if !identifier_valid(query.project_id) {
        return Err(invalid("project_id", "valid project identifier"));
    }
    if query.task_id.is_some() == query.triage_id.is_some() {
        return Err(invalid(
            "task_id",
            "provide exactly one of task_id or triage_id",
        ));
    }
    if query.attempt_id.is_some_and(|id| !identifier_valid(id)) {
        return Err(invalid("attempt_id", "valid attempt identifier"));
    }
    if query.expected_revision.is_some_and(|r| r < 1) {
        return Err(invalid("expected_revision", "positive integer"));
    }
    if query.expected_policy_revision.is_some_and(|r| r < 1) {
        return Err(invalid("expected_policy_revision", "positive integer"));
    }
    if query.task_id.is_some_and(|id| !identifier_valid(id)) {
        return Err(invalid("task_id", "valid task identifier"));
    }
    if query.triage_id.is_some_and(|id| !identifier_valid(id)) {
        return Err(invalid("triage_id", "valid triage identifier"));
    }
    Ok(())
}

/// Attach a freshly minted read-only `direction_cursor` and `meaningful_changes` delta
/// from the runtime layer without modifying any persisted state.
pub fn attach_ticket_extras(
    reply: &mut Value,
    direction_cursor: Option<String>,
    meaningful_changes: Option<Value>,
) {
    if let Some(cursor) = direction_cursor {
        apply_direction_cursor(reply, &cursor);
    }
    if let Some(changes) = meaningful_changes {
        apply_meaningful_changes(reply, changes);
    }
}

fn apply_direction_cursor(reply: &mut Value, cursor: &str) {
    reply["direction_cursor"] = Value::String(cursor.to_owned());
    inject_cursor(&mut reply["next_permitted_action"], cursor);
    if let Some(actions) = reply["recovery_actions"].as_array_mut() {
        for action in actions {
            inject_cursor(action, cursor);
        }
    }
}

fn apply_meaningful_changes(reply: &mut Value, changes: Value) {
    let has_meaningful = changes["has_changes"].as_bool().unwrap_or(false)
        || changes["count"].as_u64().unwrap_or(0) > 0;
    let items = changes
        .get("meaningful_changes")
        .cloned()
        .unwrap_or_else(|| json!([]));
    if let Some(inputs) = reply["changed_inputs"].as_object_mut() {
        inputs.insert("meaningful_changes".into(), items);
        if has_meaningful {
            inputs.insert("has_changes".into(), Value::Bool(true));
        }
    }
}

fn inject_cursor(action: &mut Value, cursor: &str) {
    let needs_cursor = matches!(action["tool"].as_str(), Some("work_claim" | "work_submit"));
    if needs_cursor && let Some(args) = action["arguments"].as_object_mut() {
        args.insert("direction_cursor".into(), Value::String(cursor.to_owned()));
    }
}

pub(super) fn project_context_view(project_id: &str, settings: &Value, kind: &str) -> Value {
    json!({
        "id": project_id,
        "name": settings["name"],
        "brief": settings["brief"].as_str().unwrap_or_default(),
        "brief_revision": settings["brief_revision"].as_i64().unwrap_or(0),
        "decisions_revision": settings["decisions_revision"].as_i64().unwrap_or(0),
        "policy": checklist_store_projects::effective_policy(&settings["policy"], kind),
        "previous_context_revision_id": settings["previous_context_revision_id"],
    })
}

pub(super) fn invalid(field: &str, expected: &str) -> ReadError {
    ReadError::Rule(
        "INVALID_INPUT",
        json!({"field": field, "expected": expected}),
    )
}
