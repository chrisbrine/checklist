//! Coordination wait commands (`work_wait_record`) and reads (`work_wait_list`) for CL-651.

mod mutations;
mod validate;

pub use mutations::apply_wait_record;

use checklist_domain::identity::identifier_valid;
use checklist_store_projects::{
    CommandResult, Fault,
    waits::{WaitFilter, load_waits_filtered},
};
use serde_json::{Value, json};
use sqlx::PgConnection;

/// Read outgoing and incoming coordination waits for a ticket, Triage, or session.
pub async fn list_waits(
    db: &mut PgConnection,
    project: &str,
    caller_session: Option<&str>,
    args: &Value,
) -> CommandResult {
    let filter = parse_wait_filter(db, project, caller_session, args).await?;
    let (outgoing, incoming) = load_waits_filtered(db, &filter).await?;
    let release_ready = outgoing.iter().chain(&incoming).filter(|w| w["release_condition_met"] == true).count();
    Ok(json!({
        "project_id": project, "direction": filter.direction, "include_closed": filter.include_closed,
        "outgoing": outgoing, "incoming": incoming,
        "counts": {"outgoing": outgoing.len(), "incoming": incoming.len(), "release_ready": release_ready},
        "grants_authority": false, "changes_readiness": false, "subscribes_session": false
    }))
}

async fn parse_wait_filter<'a>(
    db: &mut PgConnection,
    project: &'a str,
    caller_session: Option<&'a str>,
    args: &'a Value,
) -> Result<WaitFilter<'a>, Fault> {
    let task_id = optional_id(args, "task_id")?;
    let triage_id = optional_id(args, "triage_id")?;
    let explicit_session = optional_id(args, "waiter_session_id")?;
    let direction = parse_direction(args.get("direction"))?;
    let include_closed = parse_bool(args.get("include_closed"), "include_closed", false)?;
    let waiter_session_id = explicit_session.or_else(|| caller_session.filter(|_| task_id.is_none() && triage_id.is_none()));
    if let Some(tid) = task_id { ensure_ticket_exists(db, project, tid, "task_id").await?; }
    if let Some(tr) = triage_id { ensure_triage_exists(db, project, tr, "triage_id").await?; }
    Ok(WaitFilter { project_id: project, task_id, triage_id, waiter_session_id, direction, include_closed })
}

fn optional_id<'a>(args: &'a Value, field: &str) -> Result<Option<&'a str>, Fault> {
    match args.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_str()
            .filter(|s| identifier_valid(s))
            .map(Some)
            .ok_or_else(|| Fault::Rule("INVALID_INPUT", json!({"field": field}))),
    }
}

fn parse_direction(value: Option<&Value>) -> Result<&'static str, Fault> {
    match value {
        None | Some(Value::Null) => Ok("all"),
        Some(v) => match v.as_str() {
            Some("all") => Ok("all"),
            Some("incoming") => Ok("incoming"),
            Some("outgoing") => Ok("outgoing"),
            _ => Err(Fault::Rule(
                "INVALID_INPUT",
                json!({"field": "direction", "expected": ["all", "incoming", "outgoing"]}),
            )),
        },
    }
}

fn parse_bool(value: Option<&Value>, field: &str, default: bool) -> Result<bool, Fault> {
    match value {
        None | Some(Value::Null) => Ok(default),
        Some(v) => v.as_bool().ok_or_else(|| {
            Fault::Rule("INVALID_INPUT", json!({"field": field, "expected": "boolean"}))
        }),
    }
}

pub(super) async fn ensure_ticket_exists(
    db: &mut PgConnection,
    project: &str,
    task_id: &str,
    field: &str,
) -> Result<(), Fault> {
    let ok: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM checklist.tickets
         WHERE project_id=$1 AND id=$2 AND NOT purged AND NOT trashed)",
    )
    .bind(project)
    .bind(task_id)
    .fetch_one(db)
    .await?;
    if !ok {
        return Err(Fault::Rule("NOT_FOUND", json!({"field": field})));
    }
    Ok(())
}

pub(super) async fn ensure_triage_exists(
    db: &mut PgConnection,
    project: &str,
    triage_id: &str,
    field: &str,
) -> Result<(), Fault> {
    let ok: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM checklist.triages WHERE project_id=$1 AND id=$2)",
    )
    .bind(project)
    .bind(triage_id)
    .fetch_one(db)
    .await?;
    if !ok {
        return Err(Fault::Rule("NOT_FOUND", json!({"field": field})));
    }
    Ok(())
}

pub(super) async fn verified_project_session(
    db: &mut PgConnection,
    project: &str,
    session_id: &str,
    field: &str,
) -> Result<i64, Fault> {
    let Some(row) = checklist_store_projects::checkpoint::load_project_session(db, project, session_id).await? else {
        return Err(Fault::Rule("NOT_FOUND", json!({"field": field})));
    };
    if row.ended || !row.grant_active || !matches!(row.state.as_str(), "active" | "connected") {
        return Err(Fault::Rule("FORBIDDEN", json!({"field": field, "reason": "session_not_eligible_in_project"})));
    }
    Ok(row.authorization_generation)
}
