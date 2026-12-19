use super::{Actor, Error, EventDraft, Fault, Terminal, lock_project_work, service::ContextNotice};
use crate::{
    Store,
    admission::CommandOutcome,
    base::Lane,
    events::finish_transaction,
    queues::{FailureDisposition, Job, Lease, WorkerLane, enqueue_job, finish_lease, lock_lease},
};
use checklist_store_admission::queues::require_live_lease;
use checklist_store_communication_service::communication::{Author, apply};
use checklist_store_routing::routing::live_session;
use serde_json::json;
use sqlx::PgConnection;
use uuid::Uuid;

const KIND: &str = checklist_store_production_service::production::CONTEXT_NOTICE_KIND;

pub(super) async fn enqueue(
    db: &mut PgConnection,
    project: &str,
    actor: &Actor,
    notice: &ContextNotice,
) -> Result<(), Fault> {
    let Some(cutoff) = ContextNotice::cutoff(db, project).await? else {
        return Ok(());
    };
    let Some(session) = live_session(db, project, &actor.issuer, None).await? else {
        return Ok(());
    };
    let id = notice.id();
    sqlx::query(
        "INSERT INTO checklist.internal_receipts(id,project_id,family,revision,state,created_at,details)
         SELECT $1,$2,$3,1,'pending',statement_timestamp(),$4::jsonb||jsonb_build_object('incarnation',incarnation)
         FROM checklist.installation WHERE singleton",
    )
    .bind(id)
    .bind(project)
    .bind(KIND)
    .bind(json!({
        "issuer":session.session_id,"principal":session.principal,"generation":session.generation,
        "grant":session.grant_generation,"after":0,"cutoff":cutoff,"notice":notice,
    }))
    .execute(&mut *db)
    .await?;
    enqueue_job(
        db,
        &Job {
            kind: KIND,
            dedupe_key: id,
            project_id: Some(project),
            machine_id: None,
            target_id: id,
            target_generation: Some(session.generation),
        },
    )
    .await?;
    Ok(())
}

/// Deliver one context notice page; true when it claimed a notice.
pub(crate) async fn turn(store: &Store, owner: Uuid) -> Result<bool, Error> {
    let lane = WorkerLane {
        kind: KIND,
        machine_id: None,
        owner,
    };
    let Some(lease) = store.claim_jobs(&lane, 1).await?.pop() else {
        return Ok(false);
    };
    match dispatch(store, &lease).await {
        Ok(true) => Ok(true),
        Ok(false) => store.defer_job(&lease).await.map(|()| true),
        Err(error) => {
            if !matches!(error, Error::LeaseLost) {
                store
                    .fail_job(&lease, error.code(), FailureDisposition::SafeRetry)
                    .await?;
            }
            Err(error)
        }
    }
}

#[derive(sqlx::FromRow)]
struct Pending {
    project: String,
    notice: sqlx::types::Json<ContextNotice>,
    issuer: String,
    principal: String,
    generation: i64,
    grant: i64,
    incarnation: Uuid,
    after: i64,
    cutoff: i64,
}

async fn dispatch(store: &Store, lease: &Lease) -> Result<bool, Error> {
    let (mut db, _) = store.begin(Lane::Write).await?;
    let pending: Pending = sqlx::query_as(
        "SELECT project_id::text AS project,details->'notice' AS notice, details->>'issuer' AS issuer,
                details->>'principal' AS principal,(details->>'generation')::bigint AS generation,
                (details->>'grant')::bigint AS grant,(details->>'incarnation')::uuid AS incarnation,
                (details->>'after')::bigint AS after,(details->>'cutoff')::bigint AS cutoff
         FROM checklist.internal_receipts WHERE id=$1 AND family=$2 AND state='pending'",
    )
    .bind(&lease.target_id)
    .bind(KIND)
    .fetch_one(&mut *db)
    .await?;
    let project = pending.project.as_str();
    lock_project_work(&mut db, project).await?;
    let job = lock_lease(&mut db, store.identity(), lease).await?;
    if job.kind != KIND || job.project_id.as_deref() != Some(project) {
        return Err(Error::Conflict);
    }
    let current = author_is_current(&mut db, &pending, store.identity().incarnation).await?;
    let (events, next) = if current {
        deliver(&mut db, &pending).await?
    } else {
        (Vec::new(), None)
    };
    checkpoint(&mut db, lease, current, next).await?;
    finish_transaction(db, events, true).await?;
    Ok(next.is_none())
}

async fn author_is_current(
    db: &mut PgConnection,
    sender: &Pending,
    incarnation: Uuid,
) -> Result<bool, Error> {
    let archived: bool = sqlx::query_scalar("SELECT archived FROM checklist.projects WHERE id=$1")
        .bind(&sender.project)
        .fetch_one(&mut *db)
        .await?;
    if archived || sender.incarnation != incarnation {
        return Ok(false);
    }
    let session = live_session(db, &sender.project, &sender.issuer, None)
        .await
        .map_err(work_error)?;
    Ok(session.is_some_and(|row| {
        row.generation == sender.generation
            && row.principal == sender.principal
            && row.grant_generation == sender.grant
    }))
}

async fn deliver(
    db: &mut PgConnection,
    pending: &Pending,
) -> Result<(Vec<EventDraft>, Option<i64>), Error> {
    let (tickets, after) = pending
        .notice
        .batch(db, &pending.project, pending.after, pending.cutoff)
        .await
        .map_err(work_error)?;
    let mut events = Vec::new();
    for ticket in tickets {
        events.extend(send(db, &pending.project, &pending.issuer, &ticket).await?);
    }
    Ok((events, after.filter(|after| *after < pending.cutoff)))
}

async fn checkpoint(
    db: &mut PgConnection,
    lease: &Lease,
    current: bool,
    after: Option<i64>,
) -> Result<(), Error> {
    let state = match (current, after) {
        (false, _) => "revoked",
        (_, None) => "complete",
        _ => "pending",
    };
    sqlx::query(
        "UPDATE checklist.internal_receipts SET revision=revision+1,state=$2,
            details=CASE WHEN $3::bigint IS NULL THEN '{}'::jsonb
                         ELSE jsonb_set(details::jsonb,'{after}',to_jsonb($3::bigint)) END
         WHERE id=$1",
    )
    .bind(&lease.target_id)
    .bind(state)
    .bind(after)
    .execute(&mut *db)
    .await?;
    if after.is_none() {
        finish_lease(db, lease).await
    } else {
        require_live_lease(db, lease).await
    }
}

fn work_error(error: Fault) -> Error {
    match error {
        Fault::Store(error) => error,
        Fault::Rule(..) => Error::Conflict,
    }
}

async fn send(
    db: &mut PgConnection,
    project: &str,
    issuer: &str,
    ticket: &str,
) -> Result<Vec<EventDraft>, Error> {
    let work = apply(
        db,
        "message_send",
        project,
        &json!({
            "task_id":ticket,
            "body":"An agent changed the project brief or pinned decisions. Read the current project context before continuing.",
        }),
        Author::Worker(issuer),
    )
    .await?;
    match work.outcome {
        CommandOutcome::Complete(Terminal::Success(_)) => Ok(work.events),
        _ => Err(Error::Conflict),
    }
}
