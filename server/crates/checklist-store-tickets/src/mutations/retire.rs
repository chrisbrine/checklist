use super::{transition_reason, transition_target};
use crate::retirement_safe;
use checklist_domain::tickets::{closing, protected_transition};
use checklist_store_core::Error;
use checklist_store_projects::Fault;
use serde_json::{Value, json};
use sqlx::PgConnection;

pub(super) struct ValidatedTransition {
    pub(super) target: Value,
    pub(super) category: String,
    pub(super) reopening: bool,
    pub(super) reason: String,
}

pub(super) async fn validate_transition(
    db: &mut PgConnection,
    p: &str,
    task: &Value,
    args: &Value,
    is_undo: bool,
) -> Result<ValidatedTransition, Fault> {
    let action = args["action"].as_str().unwrap_or("queue");
    let target = transition_target(db, p, args, action).await?;
    let category = target["category"].as_str().ok_or(Error::Conflict)?.to_owned();
    if target["retired"] == true || protected_transition(&category) {
        return Err(Fault::code("INVALID_TRANSITION"));
    }
    retirement_safe(db, p, task).await?;
    let previous = task["status_category"].as_str().unwrap_or_default();
    let reopening = action == "reopen" || (closing(previous) && previous != category.as_str());
    let reason = transition_reason(args, reopening, &category)?;
    check_transition_rules(task, &category, reopening, is_undo)?;
    Ok(ValidatedTransition { category, target, reopening, reason: reason.to_owned() })
}

fn check_transition_rules(task: &Value, category: &str, reopening: bool, is_undo: bool) -> Result<(), Fault> {
    if reopening && !is_undo && category != "queued" {
        return Err(Fault::code("INVALID_TRANSITION"));
    }
    if category == "queued" {
        check_queue_target(task, reopening)?;
    }
    Ok(())
}

fn check_queue_target(task: &Value, reopening: bool) -> Result<(), Fault> {
    if task["archived"] == true || task["trashed"] == true {
        return Err(Fault::code("INVALID_TRANSITION"));
    }
    if !reopening && task["disposition"] == "superseded" {
        return Err(Fault::Rule("TASK_SUPERSEDED", json!({"duplicate_of_task_id": task["duplicate_of_task_id"]})));
    }
    Ok(())
}

pub(super) async fn dismiss_open_actions(db: &mut PgConnection, p: &str, task_id: &str) -> Result<(), Error> {
    sqlx::query(
        "UPDATE checklist.review_requests SET state='canceled',closed_at=statement_timestamp(),revision=revision+1
         WHERE project_id=$1 AND task_id=$2 AND closed_at IS NULL
           AND state IN ('queued','blocked','evidence_requested')",
    ).bind(p).bind(task_id).execute(&mut *db).await?;
    sqlx::query(
        "UPDATE checklist.human_requests SET state='canceled',updated_at=statement_timestamp(),revision=revision+1
         WHERE project_id=$1 AND task_id=$2 AND state NOT IN ('answered','canceled','cancelled','superseded','resolved')",
    ).bind(p).bind(task_id).execute(&mut *db).await?;
    sqlx::query(
        "UPDATE checklist.handoffs SET state='canceled',revision=revision+1
         WHERE project_id=$1 AND task_id=$2 AND state='offered'",
    ).bind(p).bind(task_id).execute(db).await?;
    Ok(())
}

pub(super) async fn close_stale_trashed_membership(db: &mut PgConnection, p: &str, task_id: &str) -> Result<(), Error> {
    sqlx::query(
        "UPDATE checklist.triage_memberships
         SET exited_at=GREATEST(joined_at,clock_timestamp()),exit_reason='trashed',revision=revision+1
         WHERE project_id=$1 AND task_id=$2 AND exited_at IS NULL",
    ).bind(p).bind(task_id).execute(db).await?;
    Ok(())
}
