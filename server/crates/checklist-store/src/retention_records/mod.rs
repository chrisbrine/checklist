//! Logical removal and cleanup planning. Storage receipts hand exact versions
//! to the object lifecycle. This component has no object-delete capability.

mod archive;
mod bytes;
mod lifecycle;
mod passes;
mod purge;
mod receipts;
mod service;

use crate::{
    Error,
    projects::{Fault, lock_project_work as lock_work},
};
use checklist_domain::identity::Digest;
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::PgConnection;

pub use archive::{cancel_for_unarchive, recheck_archive_item};
pub use bytes::{CleanupTarget, recheck_ticket_item, requeue_backup_waiters};
pub use lifecycle::{
    DueTicket, closed_policy, closed_turn, due_tickets, save_closed_policy, ticket_status_changed,
};
pub use receipts::advance_removal;
pub use service::{Retention, RetentionError};

const LIMIT: i64 = 20_000;

async fn read_token(db: &mut PgConnection) -> Result<String, Error> {
    Ok(sqlx::query_scalar("SELECT pg_current_snapshot()::text")
        .fetch_one(db)
        .await?)
}

async fn lock_corpus(db: &mut PgConnection) -> Result<bool, Error> {
    Ok(sqlx::query_scalar(
        "SELECT index_ready FROM checklist.epic_reference_fence WHERE singleton FOR UPDATE",
    )
    .fetch_one(db)
    .await?)
}

/// Call after any required removal fences. Project writers lock the corpus
/// before the work row.
async fn lock_plan_inputs(db: &mut PgConnection, project: &str) -> Result<bool, Error> {
    let ready = lock_corpus(db).await?;
    lock_work(db, project).await?;
    Ok(ready)
}

/// Check the snapshot only after locking both plan inputs.
async fn validate_snapshot(
    db: &mut PgConnection,
    project: &str,
    before: &str,
) -> Result<bool, Error> {
    if !lock_plan_inputs(db, project).await? {
        return Ok(false);
    }
    Ok(sqlx::query_scalar(
        "WITH current AS (SELECT pg_current_snapshot() AS snapshot)
         SELECT pg_snapshot_xmax(snapshot) <= pg_snapshot_xmax($1::text::pg_snapshot)
           AND NOT EXISTS (SELECT FROM pg_snapshot_xip($1::text::pg_snapshot) AS pending(xid)
               WHERE pg_visible_in_snapshot(xid,snapshot)
                   AND xid IS DISTINCT FROM pg_current_xact_id_if_assigned())
         FROM current",
    )
    .bind(before)
    .fetch_one(db)
    .await?)
}

async fn lock_removal(db: &mut PgConnection, project: &str) -> Result<(), Error> {
    sqlx::query("SELECT epoch FROM checklist.store_removal_fence FOR UPDATE")
        .fetch_one(&mut *db)
        .await?;
    sqlx::query(
        "SELECT epoch FROM checklist.project_removal_fences WHERE project_id=$1 FOR UPDATE",
    )
    .bind(project)
    .fetch_optional(db)
    .await?
    .ok_or(Error::NotFound)?;
    Ok(())
}

fn digest(value: &impl Serialize) -> Result<String, Fault> {
    Ok(Digest::canonical(value).map_err(Error::from)?.to_string())
}

fn revision(args: &Value, current: i64) -> Result<(), Fault> {
    match args.get("expected_revision") {
        None => Err(Fault::code("REVISION_REQUIRED")),
        Some(value) if value.as_i64() == Some(current) => Ok(()),
        Some(value) if value.as_i64().is_some_and(|value| value > 0) => {
            Err(Fault::code("REVISION_CONFLICT"))
        }
        _ => Err(Fault::code("INVALID_INPUT")),
    }
}

async fn ticket(db: &mut PgConnection, project: &str, lookup: &str) -> Result<Ticket, Fault> {
    let data: Value = sqlx::query_scalar(
        "SELECT to_jsonb(t)||jsonb_build_object('category',s.category)
         FROM checklist.tickets t LEFT JOIN checklist.statuses s
           ON (s.project_id,s.id)=(t.project_id,t.status_id)
         WHERE t.project_id=$1 AND (t.id=$2 OR t.key=$2)
         ORDER BY (t.id=$2) DESC LIMIT 1",
    )
    .bind(project)
    .bind(lookup)
    .fetch_optional(db)
    .await?
    .ok_or(Error::NotFound)?;
    if data["purged"] == true {
        return Err(Fault::code("TICKET_PURGED"));
    }
    Ok(Ticket {
        id: data["id"].as_str().ok_or(Error::Conflict)?.to_owned(),
        revision: data["revision"].as_i64().ok_or(Error::Conflict)?,
        data,
    })
}

struct Ticket {
    id: String,
    revision: i64,
    data: Value,
}

async fn safe_ticket(
    db: &mut PgConnection,
    project: &str,
    ticket: &Ticket,
    owner_requests: bool,
) -> Result<(), Fault> {
    let (working, running, request): (bool, bool, bool) = sqlx::query_as(
        "SELECT EXISTS(SELECT FROM checklist.attempts WHERE project_id=$1 AND task_id=$2 AND state='active')
          OR EXISTS(SELECT FROM checklist.review_requests WHERE project_id=$1 AND task_id=$2
                      AND state NOT IN ('pass','reject','passed','rejected','closed','canceled','cancelled','superseded','resolved','waived','returned','evidence_missing','not_run','blocked')),
          EXISTS(SELECT FROM checklist.workflow_records
            WHERE (project_id=$1 OR project_id IS NULL) AND family='source_execution'
              AND COALESCE(task_id,details->>'task_id')=$2
              AND (COALESCE(state,details->>'state') IN ('queued','running','interrupted','unknown')
                   OR details->'process_stop_unverified'='true'::jsonb)),
          EXISTS(SELECT FROM checklist.human_requests
            WHERE project_id=$1 AND task_id=$2
               AND state NOT IN ('answered','canceled','cancelled','superseded','resolved'))",
    ).bind(project).bind(&ticket.id).fetch_one(db).await?;
    if working
        || !ticket.data["active_attempt_id"].is_null()
        || !ticket.data["details"]["active_verification_request_id"].is_null()
    {
        return Err(Fault::code("CLAIM_CONFLICT"));
    }
    if running {
        return Err(Fault::code("SOURCE_EXECUTION_ACTIVE"));
    }
    if owner_requests && request {
        return Err(Fault::code("OWNER_REQUEST_PENDING"));
    }
    Ok(())
}

fn failure(code: &'static str) -> Fault {
    Fault::Rule(code, json!({}))
}
