//! Target, duplicate, and event helpers for coordination wait mutations (CL-651).

use super::{ensure_ticket_exists, ensure_triage_exists, optional_id, verified_project_session};
use crate::work::TriageWrite;
use checklist_store_projects::{Fault, waits::COORDINATION_WAIT_FAMILY};
use serde_json::{Value, json};
use sqlx::PgConnection;

#[derive(Clone)]
pub(super) struct TargetSpec {
    pub kind: &'static str,
    pub id: String,
    pub generation: Option<i64>,
}

pub(super) fn require_wait_id(args: &Value) -> Result<&str, Fault> {
    optional_id(args, "wait_id")?
        .ok_or_else(|| Fault::Rule("INVALID_INPUT", json!({"field": "wait_id"})))
}

pub(super) async fn load_wait_for_update(
    db: &mut PgConnection,
    project: &str,
    wait_id: &str,
) -> Result<(i64, String, Option<String>, Option<String>, Value), Fault> {
    sqlx::query_as(
        "SELECT revision::bigint, state, task_id::text, parent_id::text, details
         FROM checklist.workflow_records
         WHERE project_id=$1 AND id=$2 AND family=$3 FOR UPDATE",
    )
    .bind(project)
    .bind(wait_id)
    .bind(COORDINATION_WAIT_FAMILY)
    .fetch_optional(db)
    .await?
    .ok_or_else(|| Fault::Rule("NOT_FOUND", json!({"field": "wait_id"})))
}

pub(super) fn resolve_target(args: &Value, required: bool) -> Result<Option<TargetSpec>, Fault> {
    let task = optional_id(args, "target_task_id")?;
    let triage = optional_id(args, "target_triage_id")?;
    let session = optional_id(args, "target_session_id")?;
    let count = usize::from(task.is_some())
        + usize::from(triage.is_some())
        + usize::from(session.is_some());
    if count > 1 || (required && count == 0) {
        return Err(Fault::Rule(
            "INVALID_INPUT",
            json!({"field": "target_task_id", "expected": "exactly one of target_task_id, target_triage_id, or target_session_id"}),
        ));
    }
    if let Some(id) = task {
        return Ok(Some(TargetSpec { kind: "ticket", id: id.to_owned(), generation: None }));
    }
    if let Some(id) = triage {
        return Ok(Some(TargetSpec { kind: "triage", id: id.to_owned(), generation: None }));
    }
    if let Some(id) = session {
        return Ok(Some(TargetSpec { kind: "session", id: id.to_owned(), generation: None }));
    }
    Ok(None)
}

pub(super) async fn verify_target(
    db: &mut PgConnection,
    project: &str,
    mut spec: TargetSpec,
    waiting_task: Option<&str>,
) -> Result<TargetSpec, Fault> {
    match spec.kind {
        "ticket" => {
            if waiting_task == Some(spec.id.as_str()) {
                return Err(Fault::Rule(
                    "INVALID_INPUT",
                    json!({"field": "target_task_id", "expected": "ticket distinct from waiting_task_id"}),
                ));
            }
            ensure_ticket_exists(db, project, &spec.id, "target_task_id").await?;
        }
        "triage" => ensure_triage_exists(db, project, &spec.id, "target_triage_id").await?,
        "session" => {
            spec.generation =
                Some(verified_project_session(db, project, &spec.id, "target_session_id").await?);
        }
        _ => return Err(Fault::code("INVALID_INPUT")),
    }
    Ok(spec)
}

pub(super) async fn verify_responsible_session(
    db: &mut PgConnection,
    project: &str,
    responsible: &Value,
) -> Result<(), Fault> {
    if responsible["kind"] == "session"
        && let Some(sid) = responsible["session_id"].as_str()
    {
        verified_project_session(db, project, sid, "responsible_party").await?;
    }
    Ok(())
}

pub(super) async fn check_duplicate_active(
    db: &mut PgConnection,
    project: &str,
    parent_id: &str,
    dkey: &str,
    exclude_id: Option<&str>,
) -> Result<(), Fault> {
    let existing: Option<(String, i64)> = sqlx::query_as(
        "SELECT id::text, revision::bigint FROM checklist.workflow_records
         WHERE project_id=$1 AND family=$2 AND parent_id=$3
           AND state='active' AND details->>'dedup_key'=$4
           AND ($5::text IS NULL OR id<>$5)
         LIMIT 1",
    )
    .bind(project)
    .bind(COORDINATION_WAIT_FAMILY)
    .bind(parent_id)
    .bind(dkey)
    .bind(exclude_id)
    .fetch_optional(db)
    .await?;
    if let Some((id, rev)) = existing {
        return Err(Fault::Rule(
            "DUPLICATE_WAIT",
            json!({"existing_wait_id": id, "existing_revision": rev}),
        ));
    }
    Ok(())
}

pub(super) fn emit_wait_event(
    work: &mut TriageWrite<'_>,
    waiting_task: Option<&str>,
    target_id: &str,
    kind: &str,
    rev: i64,
    wait_id: &str,
) {
    let entity = waiting_task.unwrap_or(target_id);
    let entity_kind = if waiting_task.is_some() { "task" } else { "wait" };
    work.events.push(work.actor.event(
        work.project,
        (entity, entity_kind),
        kind,
        rev,
        json!({"wait_id": wait_id, "waiting_task_id": waiting_task, "target_id": target_id}),
    ));
}
