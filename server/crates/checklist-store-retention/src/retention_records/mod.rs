//! Logical removal and cleanup planning. Storage receipts hand exact versions
//! to the object lifecycle. This component has no object-delete capability.

pub mod archive;
pub mod bytes;
mod inputs;
pub mod lifecycle;
pub mod passes;
mod preview_payloads;
mod preview_refs;
mod purge;
pub mod queued;
mod receipts;
mod validation;

pub use validation::validate;

use checklist_domain::identity::Digest;
use checklist_store_core::{Error, lock_project_work as lock_work};
use checklist_store_projects::Fault;
use checklist_store_retention_effects::lock_corpus;
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::PgConnection;

pub use archive::{cancel_for_unarchive, recheck_archive_item};
pub use bytes::{
    CleanupTarget, ExactRecheck, RecheckScan, prescan_recheck, recheck_ticket_item,
    recheck_with_scan as recheck_exact_item, requeue_backup_waiters,
};
pub use checklist_store_retention_effects::{
    DueTicket, advance_removal, closed_policy, save_closed_policy, ticket_status_changed,
};

const LIMIT: i64 = 20_000;

/// Call after any required removal fences. Project writers lock the corpus
/// before the work row.
pub async fn lock_plan_inputs(db: &mut PgConnection, project: &str) -> Result<bool, Error> {
    let ready = lock_corpus(db).await?;
    lock_work(db, project).await?;
    Ok(ready)
}

/// The oldest transaction the current snapshot cannot see. Read it before a
/// store-wide match: a later statement snapshot can only have a newer one, so
/// a reread from this horizon never misses a write the match did not see.
async fn snapshot_horizon(db: &mut PgConnection) -> Result<String, Error> {
    Ok(
        sqlx::query_scalar("SELECT pg_snapshot_xmin(pg_current_snapshot())::text")
            .fetch_one(db)
            .await?,
    )
}

/// Both the oldest invisible xid (`xmin`) and the full snapshot string of the
/// current snapshot, read atomically from one `pg_current_snapshot()` call.
async fn snapshot_state(db: &mut PgConnection) -> Result<(String, String), Error> {
    Ok(sqlx::query_as(
        "SELECT pg_snapshot_xmin(s)::text,s::text FROM (SELECT pg_current_snapshot() AS s) cur",
    )
    .fetch_one(db)
    .await?)
}

fn digest(value: &impl Serialize) -> Result<String, Fault> {
    Ok(Digest::canonical(value).map_err(Error::from)?.to_string())
}

/// Refuse a missing `expected_revision` before the record is loaded, with the
/// refusal `revision` gives after the load.
fn revision_given(args: &Value) -> Result<(), Fault> {
    if args.get("expected_revision").is_some() {
        return Ok(());
    }
    Err(Fault::Rule(
        "REVISION_REQUIRED",
        json!({
            "field": "expected_revision",
            "next_step": "Read the current record and pass its revision as expected_revision."
        }),
    ))
}

fn revision(args: &Value, current: i64) -> Result<(), Fault> {
    revision_given(args)?;
    match args["expected_revision"].as_i64() {
        Some(value) if value == current => Ok(()),
        Some(value) if value > 0 => Err(Fault::code("REVISION_CONFLICT")),
        _ => Err(Fault::code("INVALID_INPUT")),
    }
}

async fn ticket(db: &mut PgConnection, project: &str, lookup: &str) -> Result<Ticket, Fault> {
    let resolved = checklist_store_projects::keys::resolve_id(
        db,
        project,
        checklist_store_projects::keys::KeyKind::Task,
        "task_id",
        lookup,
    )
    .await?;
    let data: Value = sqlx::query_scalar(
        "SELECT to_jsonb(t)||jsonb_build_object('category',s.category)
         FROM checklist.tickets t LEFT JOIN checklist.statuses s
           ON (s.project_id,s.id)=(t.project_id,t.status_id)
         WHERE t.project_id=$1 AND t.id=$2",
    )
    .bind(project)
    .bind(&resolved)
    .fetch_optional(db)
    .await?
    .ok_or_else(|| Fault::Rule("NOT_FOUND", json!({"field": "task_id"})))?;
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

pub fn failure(code: &'static str) -> Fault {
    Fault::Rule(code, json!({}))
}
