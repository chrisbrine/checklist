//! Cause-differentiated `STALE_CLAIM` and active review conflict helpers for review routes (CL-839).

use crate::{StaleAttempt, stale_for_attempt};
use checklist_store_core::Error;
use checklist_store_projects::{Actor, Fault, ReadError};
use serde_json::{Value, json};
use sqlx::PgConnection;

/// Minimal normalized view of a review/implementation attempt needed for `STALE_CLAIM` diagnosis.
pub struct ReviewAttemptRef<'a> {
    pub id: &'a str,
    pub state: &'a str,
    pub session: Option<&'a str>,
    pub principal: Option<&'a str>,
    pub same_store: bool,
}

/// Diagnose why a review or submit attempt failed claim verification.
pub async fn stale_review_attempt(
    db: &mut PgConnection,
    (ticket, task): (&Value, &str),
    actor: &Actor,
    attempt: &ReviewAttemptRef<'_>,
    (has_live_binding, bound_to_live, is_live_top): (bool, bool, bool),
) -> Result<Fault, Fault> {
    let same_session = if has_live_binding {
        attempt.session == Some(actor.issuer.as_str())
    } else {
        attempt.session.is_none() && attempt.principal == Some(actor.principal.as_str())
    };
    let state = if !is_live_top && attempt.state == "active" {
        "ended"
    } else {
        attempt.state
    };
    let snap = StaleAttempt {
        id: attempt.id,
        state,
        session: attempt.session,
        same_store: attempt.same_store,
        caller_holds_session: is_live_top && same_session,
        binding_changed: is_live_top && has_live_binding && !bound_to_live,
        caller_session: actor.proof.is_none().then_some(actor.issuer.as_str()),
    };
    stale_for_attempt(db, ticket, task, &snap).await
}

type ReviewConflictRow = (String, Option<String>, Option<String>, bool, bool);

/// Build a structured `CLAIM_CONFLICT` error when a review request is already actively claimed.
pub async fn active_review_conflict(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    request_id: &str,
    caller_issuer: &str,
) -> Result<ReadError, ReadError> {
    let holder: Option<ReviewConflictRow> = sqlx::query_as(
        "SELECT a.id::text, a.session_id::text, s.state, s.ended_at IS NOT NULL,
                (a.authority_incarnation IS NOT DISTINCT FROM i.incarnation
                 AND a.authority_epoch IS NOT DISTINCT FROM i.authority_epoch) AS same_store
         FROM checklist.attempts a
         CROSS JOIN checklist.installation i
         LEFT JOIN checklist.sessions s ON s.id = a.session_id
         WHERE i.singleton AND a.project_id=$1 AND a.task_id=$2 AND a.state='active'
           AND a.parent_attempt_id IS NULL
         ORDER BY COALESCE(a.review_request_id = $3, false) DESC, a.started_at DESC LIMIT 1",
    )
    .bind(project)
    .bind(task)
    .bind(request_id)
    .fetch_optional(db)
    .await
    .map_err(Error::from)?;
    let Some((attempt_id, session_id, session_state, ended, same_store)) = holder else {
        return Ok(Fault::Rule(
            "REVIEW_TARGET_MISMATCH",
            json!({"review_request_id":request_id,"request_state":"active","expected_state":"queued"}),
        )
        .into());
    };
    let self_held = session_id.as_deref() == Some(caller_issuer);
    let (recovery, next_step) = if self_held && !same_store {
        (
            "work_recover",
            "Call work_recover with project_id, task_id, expected_revision, action=\"confirm_stopped_revoke\", observation_refs, file_state_refs, and reason.",
        )
    } else {
        (
            "work_takeover",
            "Call work_takeover with project_id, task_id, current expected_revision, and a reason to take over the active review claim.",
        )
    };
    Ok(Fault::Rule(
        "CLAIM_CONFLICT",
        json!({
            "current_attempt_id": attempt_id,
            "review_request_id": request_id,
            "holder_is_caller": self_held,
            "holder_session_id": session_id,
            "holder_session_state": session_state,
            "holder_session_ended": ended,
            "recovery_tool": recovery,
            "next_step": next_step,
        }),
    )
    .into())
}
