//! Bulk readiness changes (`Mark Ready` and `Back to Draft`) with Undo (CL-914).

use super::*;
use checklist_domain::tickets::{bulk_readiness_eligible, bulk_readiness_failure};
use phases::BatchChecks;

pub(super) fn validate(change: &Value) -> Result<(), Fault> {
    match change["to"].as_str() {
        Some("ready" | "draft") => Ok(()),
        _ => Err(Fault::code("INVALID_INPUT")),
    }
}

pub(super) fn check_eligible(task: &Value, target: &str) -> Result<(), Fault> {
    match bulk_readiness_eligible(task, target) {
        Ok(()) => Ok(()),
        Err("TASK_SUPERSEDED") => Err(Fault::Rule(
            "TASK_SUPERSEDED",
            json!({"duplicate_of_task_id": task["duplicate_of_task_id"]}),
        )),
        Err(code) => Err(Fault::code(code)),
    }
}

pub(super) fn preview(
    tid: &str,
    task: &Value,
    checks: &BatchChecks,
    comp: &Value,
    row: &mut Value,
) -> Result<(), Fault> {
    preview::check_retirement_cached(tid, task, checks)?;
    let target = comp["to"]
        .as_str()
        .ok_or_else(|| Fault::code("INVALID_INPUT"))?;
    check_eligible(task, target)?;
    (row["would_change"], row["target_readiness"]) = (json!(true), json!(target));
    Ok(())
}

pub(super) async fn apply(
    db: &mut PgConnection,
    p: &str,
    task: &Value,
    call: &mut Value,
    comp: &Value,
    effects: &mut Effects<'_>,
) -> Result<i64, Fault> {
    let target = comp["to"]
        .as_str()
        .ok_or_else(|| Fault::code("INVALID_INPUT"))?;
    check_eligible(task, target)?;
    call["patch"] = json!({"readiness": target});
    edit(db, p, task, call, effects.actor, effects.events).await
}

pub(super) fn failure_reason(code: &str, undo: bool) -> Option<(&'static str, &'static str)> {
    bulk_readiness_failure(code, undo)
}
