//! Bulk readiness changes (`Mark Ready` and `Back to Draft`) with Undo (CL-914).

use super::*;
use checklist_domain::tickets::{closing, readiness_target_error};

const READINESS_FAILURES: &[(&str, &str, &str)] = &[
    ("NOT_READY", "Add a brief before marking this ticket Ready.",
     "Write a brief for this ticket or exclude it from tasks."),
    ("TASK_SUPERSEDED", "This ticket is superseded by a duplicate target and cannot be marked Ready.",
     "Reopen the superseded ticket explicitly or exclude it from tasks."),
    ("INVALID_TRANSITION", "Closed, archived, or trashed tickets cannot change readiness.",
     "Reopen or restore the ticket first, or exclude it from tasks."),
    ("ALREADY_IN_STATE", "This ticket already has the requested readiness.",
     "Remove this ticket from tasks; no readiness change is needed."),
];

pub(super) fn validate(change: &Value) -> Result<(), Fault> {
    match change["to"].as_str() {
        Some("ready" | "draft") => Ok(()),
        _ => Err(Fault::code("INVALID_INPUT")),
    }
}

pub(super) fn check_eligible(task: &Value, target: &str) -> Result<(), Fault> {
    if task["trashed"] == true
        || task["archived"] == true
        || task["status_category"].as_str().is_some_and(closing)
    {
        return Err(Fault::code("INVALID_TRANSITION"));
    }
    if task["readiness"].as_str() == Some(target) {
        return Err(Fault::code("ALREADY_IN_STATE"));
    }
    let brief = task["brief"].as_str().unwrap_or_default();
    match readiness_target_error(target, brief, task["disposition"] == "superseded") {
        Some("TASK_SUPERSEDED") => Err(Fault::Rule(
            "TASK_SUPERSEDED",
            json!({"duplicate_of_task_id": task["duplicate_of_task_id"]}),
        )),
        Some(code) => Err(Fault::code(code)),
        None => Ok(()),
    }
}

pub(super) async fn preview(
    db: &mut PgConnection,
    (p, task_id): (&str, &str),
    (input, task): (&Value, &Value),
    mutation: &Mutation<'_>,
    row: &mut Value,
) -> Result<(), Fault> {
    preview::check_common(input, task)?;
    let (mut call, mut comp) = (input.clone(), mutation.change.clone());
    operation::prepare_undo(db, (p, task_id), task, mutation, &mut call, &mut comp).await?;
    retirement_safe(db, p, task).await?;
    let target = comp["to"].as_str().ok_or_else(|| Fault::code("INVALID_INPUT"))?;
    check_eligible(task, target)?;
    row["would_change"] = json!(true);
    row["target_readiness"] = json!(target);
    Ok(())
}

pub(super) async fn apply(
    db: &mut PgConnection,
    p: &str,
    task: &Value,
    call: &mut Value,
    compensation: &Value,
    effects: &mut Effects<'_>,
) -> Result<i64, Fault> {
    let target = compensation["to"].as_str().ok_or_else(|| Fault::code("INVALID_INPUT"))?;
    check_eligible(task, target)?;
    call["patch"] = json!({"readiness": target});
    edit(db, p, task, call, effects.actor, effects.events).await
}

pub(super) fn failure_reason(code: &str, undo: bool) -> Option<(&'static str, &'static str)> {
    if code == "UNDO_CONFLICT" && undo {
        return Some((
            "This ticket changed after the bulk readiness edit. Undo keeps the newer revision.",
            "Review the ticket's newer state and exclude it from tasks to undo the remaining rows.",
        ));
    }
    READINESS_FAILURES.iter().find(|(c, _, _)| *c == code).map(|(_, r, n)| (*r, *n))
}
