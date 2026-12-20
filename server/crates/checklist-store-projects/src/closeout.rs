//! Compact ticket closeout obligations surfaced on Done and Canceled transitions (CL-326).

mod classify;
mod db;

use checklist_store_core::Error;
use classify::{PROCEDURE_REF, build_actions, build_wait_notices, classify_sessions, project_note};
use serde_json::{Value, json};
use sqlx::PgConnection;

/// Load closeout obligations for a Done or Canceled ticket, scoped to `viewer_session` (`None` for owner).
pub async fn load(
    db: &mut PgConnection,
    project_id: &str,
    task_id: &str,
    status_category: &str,
    viewer_session: Option<&str>,
) -> Result<Value, Error> {
    let scope = (project_id, task_id);
    let is_done = matches!(status_category, "done" | "completed");
    let category = if is_done { "done" } else { "canceled" };
    let evidence = db::load_evidence(db, scope).await?;
    let waits = crate::waits::load_waits_for_target(db, project_id, task_id, false).await?;
    let (dispatched, dep_and_msg, notes) = db::load_notice_data(db, scope, is_done, viewer_session).await?;
    let mut notices = build_wait_notices(&waits, &dispatched, is_done);
    let (has_waits, has_deps) = (
        !notices.is_empty(),
        dep_and_msg.iter().any(|n| n["kind"] == "dependent_ticket"),
    );
    notices.extend(dep_and_msg);
    let (session_rows, activity) = db::load_candidate_sessions(db, scope).await?;
    let (specific, uncertain, excluded, reasons) = classify_sessions(&session_rows, &activity);
    let steps: Vec<Value> = notes.into_iter().map(project_note).collect();
    let flags = [
        evidence.iter().any(|item| item["kind"] != "upload"),
        evidence.iter().any(|item| item["kind"] == "upload"),
        has_waits,
        has_deps,
        !specific.is_empty(),
    ];
    let actions = build_actions(scope, is_done, flags);
    Ok(json!({
        "status_category": category, "automatic_host_deletion": false, "procedure_ref": PROCEDURE_REF,
        "outstanding_evidence_receipts": evidence, "remaining_notices": notices,
        "ticket_specific_sessions": specific, "uncertain_sessions": uncertain,
        "excluded_sessions": {"count": excluded, "reasons": reasons},
        "closeout_step_results": steps, "supported_actions": actions
    }))
}
