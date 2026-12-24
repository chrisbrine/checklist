//! Cause-differentiated `STALE_CLAIM` diagnosis for `work_source_capture` (CL-839).

use crate::{StaleAttempt, revision_mismatch_fault, stale_for_attempt, stale_no_active_attempt};
use checklist_store_projects::Fault;
use serde_json::{Value, json};
use sqlx::PgConnection;

#[derive(sqlx::FromRow)]
struct TicketRow {
    revision: i64,
    active_attempt_id: Option<String>,
    status_category: String,
    purged: bool,
    trashed: bool,
}

#[derive(sqlx::FromRow)]
struct AttemptRow {
    id: String,
    task_id: String,
    state: String,
    phase: String,
    session_id: Option<String>,
    generation: Option<i64>,
    revision: i64,
    workspace_id: Option<String>,
    parent_attempt_id: Option<String>,
    same_store: bool,
}

impl AttemptRow {
    fn active_on_task(&self, task: &str, active_id: Option<&str>) -> bool {
        self.state == "active"
            && self.same_store
            && self.task_id == task
            && self.phase == "implementation"
            && self.parent_attempt_id.is_none()
            && active_id == Some(self.id.as_str())
    }
}

/// Diagnose why `work_source_capture` could not bind the target ticket/attempt, returning a
/// structured `STALE_CLAIM` fault distinguishing another holder, a new session/generation of
/// the same conversation, or an ended attempt.
pub async fn stale_capture_fault(
    db: &mut PgConnection,
    (project, task, attempt_id): (&str, &str, &str),
    caller: (&str, i64, &str),
    expected_revs: (i64, i64),
) -> Result<Fault, Fault> {
    let Some(ticket_row) = load_ticket(db, project, task).await? else {
        return Ok(Fault::code("STALE_CLAIM"));
    };
    if ticket_row.purged || ticket_row.trashed {
        return Ok(Fault::code("STALE_CLAIM"));
    }
    let ticket = json!({
        "id": task,
        "revision": ticket_row.revision,
        "active_attempt_id": ticket_row.active_attempt_id,
        "status_category": ticket_row.status_category,
    });
    let Some(att) = load_attempt(db, project, attempt_id).await? else {
        return Ok(stale_no_active_attempt(&ticket, task, Some(attempt_id)));
    };
    diagnose_attempt(
        db,
        (&ticket, &ticket_row, task),
        &att,
        caller,
        expected_revs,
    )
    .await
}

async fn diagnose_attempt(
    db: &mut PgConnection,
    (ticket, ticket_row, task): (&Value, &TicketRow, &str),
    att: &AttemptRow,
    (caller_session, caller_generation, caller_workspace): (&str, i64, &str),
    (expected_ticket_rev, expected_attempt_rev): (i64, i64),
) -> Result<Fault, Fault> {
    let caller_holds = att.session_id.as_deref() == Some(caller_session);
    let binding_changed = caller_holds
        && (att.generation != Some(caller_generation)
            || att.workspace_id.as_deref() != Some(caller_workspace));
    if !att.active_on_task(task, ticket_row.active_attempt_id.as_deref()) {
        let state = if att.state == "active" {
            "ended"
        } else {
            &att.state
        };
        let snap = build_snap(att, state, caller_session, (caller_holds, binding_changed));
        return stale_for_attempt(db, ticket, task, &snap).await;
    }
    let rev_drift =
        ticket_row.revision != expected_ticket_rev || att.revision != expected_attempt_rev;
    let snap = build_snap(
        att,
        &att.state,
        caller_session,
        (
            caller_holds,
            binding_changed || (caller_holds && !rev_drift),
        ),
    );
    if caller_holds && !binding_changed && rev_drift {
        return revision_mismatch_fault(db, ticket, task, &snap).await;
    }
    stale_for_attempt(db, ticket, task, &snap).await
}

fn build_snap<'a>(
    att: &'a AttemptRow,
    state: &'a str,
    caller_session: &'a str,
    (caller_holds_session, binding_changed): (bool, bool),
) -> StaleAttempt<'a> {
    StaleAttempt {
        id: &att.id,
        state,
        session: att.session_id.as_deref(),
        same_store: att.same_store,
        caller_holds_session,
        binding_changed,
        caller_session: Some(caller_session),
    }
}

async fn load_ticket(
    db: &mut PgConnection,
    project: &str,
    task: &str,
) -> Result<Option<TicketRow>, Fault> {
    let row = sqlx::query_as(
        "SELECT t.revision::bigint AS revision, t.active_attempt_id::text AS active_attempt_id,
                s.category::text AS status_category, t.purged, t.trashed
         FROM checklist.tickets t
         JOIN checklist.statuses s ON s.project_id = t.project_id AND s.id = t.status_id
         WHERE t.project_id = $1 AND t.id = $2",
    )
    .bind(project)
    .bind(task)
    .fetch_optional(&mut *db)
    .await?;
    Ok(row)
}

async fn load_attempt(
    db: &mut PgConnection,
    project: &str,
    attempt_id: &str,
) -> Result<Option<AttemptRow>, Fault> {
    let row = sqlx::query_as(
        "SELECT a.id::text AS id, a.task_id::text AS task_id, a.state::text AS state,
                a.phase::text AS phase, a.session_id::text AS session_id,
                a.authorization_generation::bigint AS generation, a.revision::bigint AS revision,
                a.details->>'workspace_id' AS workspace_id,
                a.parent_attempt_id::text AS parent_attempt_id,
                (i.incarnation IS NOT DISTINCT FROM a.authority_incarnation
                    AND i.authority_epoch IS NOT DISTINCT FROM a.authority_epoch) AS same_store
         FROM checklist.installation i
         JOIN checklist.attempts a ON a.project_id = $1 AND a.id = $2
         WHERE i.singleton",
    )
    .bind(project)
    .bind(attempt_id)
    .fetch_optional(&mut *db)
    .await?;
    Ok(row)
}
