use super::{
    bytes, lock_removal, lock_work, passes, purge, read_token, safe_ticket, ticket,
    validate_snapshot,
};
use crate::{
    Error, Store,
    base::{Lane, mark_semantic},
    events::finish_transaction,
    projects::Fault,
};
use checklist_domain::retention_records::ClosedPolicy;
use serde_json::{Value, json};
use sqlx::PgConnection;

pub async fn closed_policy(db: &mut PgConnection, project: &str) -> Result<ClosedPolicy, Error> {
    let (closed_days, closed_purge_enabled, done_evidence_enabled) = sqlx::query_as(
        "SELECT closed_days,closed_purge_enabled,done_evidence_enabled FROM checklist.projects WHERE id=$1",
    ).bind(project).fetch_optional(db).await?.ok_or(Error::NotFound)?;
    Ok(ClosedPolicy {
        closed_days,
        closed_purge_enabled,
        done_evidence_enabled,
    })
}

/// Invoke after the guarded settings revision write, with the project work
/// fence already held. Ordinary project edits retain the existing values.
pub async fn save_closed_policy(
    db: &mut PgConnection,
    project: &str,
    policy: ClosedPolicy,
) -> Result<(), Error> {
    if !policy.is_valid() {
        return Err(Error::InvalidInput);
    }
    sqlx::query(
        "UPDATE checklist.projects SET closed_days=$2,closed_purge_enabled=$3,done_evidence_enabled=$4 WHERE id=$1",
    ).bind(project).bind(policy.closed_days).bind(policy.closed_purge_enabled)
        .bind(policy.done_evidence_enabled).execute(&mut *db).await?;
    sqlx::query("UPDATE checklist.project_cleanup_heads SET planning='{}' WHERE project_id=$1")
        .bind(project)
        .execute(&mut *db)
        .await?;
    sqlx::query(
        "UPDATE checklist.objects o SET retain_until=t.closed_at+($2*interval '24 hours')
         FROM checklist.tickets t WHERE (t.project_id,t.id)=(o.project_id,o.ticket_id)
            AND t.project_id=$1 AND t.closed_at IS NOT NULL AND NOT t.purged
            AND o.bucket_role='managed' AND o.state='available'",
    )
    .bind(project)
    .bind(policy.closed_days)
    .execute(db)
    .await?;
    Ok(())
}

/// Recalculate recoverable object timing in the same transaction that closes
/// or reopens a ticket. 3I invokes this after status and closed_at are set.
pub async fn ticket_status_changed(
    db: &mut PgConnection,
    project: &str,
    task: &str,
) -> Result<(), Error> {
    sqlx::query(
        "UPDATE checklist.objects o SET retain_until=t.closed_at+(p.closed_days*interval '24 hours')
         FROM checklist.tickets t JOIN checklist.projects p ON p.id=t.project_id
         WHERE (t.project_id,t.id)=(o.project_id,o.ticket_id) AND t.project_id=$1 AND t.id=$2
           AND NOT t.purged AND o.bucket_role='managed' AND o.state='available'",
    ).bind(project).bind(task).execute(&mut *db).await?;
    // Preserve the ordinary sweep cursor. The durable queue carries the
    // latest exact wake, including when a prior wake is already leased.
    sqlx::query(
        "INSERT INTO checklist.worker_jobs(id,kind,dedupe_key,project_id,target_id,state,available_at)
         SELECT gen_random_uuid(),'closed_evidence',gen_random_uuid()::text,$1,$2,'ready',clock_timestamp()
           FROM checklist.tickets t JOIN checklist.statuses s ON (t.project_id,t.status_id)=(s.project_id,s.id)
           JOIN checklist.projects p ON p.id=t.project_id
           WHERE t.project_id=$1 AND t.id=$2 AND NOT t.purged AND p.done_evidence_enabled
             AND s.category IN ('done','completed')",
    ).bind(project).bind(task).execute(db).await?;
    Ok(())
}

#[derive(Debug, PartialEq, sqlx::FromRow)]
pub struct DueTicket {
    pub id: String,
    pub done_evidence: bool,
}

/// Cursor used by the existing project round. Failed or held tickets never
/// prevent the caller from scanning the next page.
pub async fn due_tickets(
    store: &Store,
    project: &str,
    after: Option<&str>,
) -> Result<Vec<DueTicket>, Error> {
    let (mut tx, _) = store.begin(Lane::Snapshot).await?;
    let found = sqlx::query_as::<_, DueTicket>(include_str!("due.sql"))
        .bind(project)
        .bind(after)
        .bind(Option::<&str>::None)
        .bind(32_i64)
        .fetch_all(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(found)
}

enum ClosedPlan {
    Purge,
    Done {
        task: super::Ticket,
        settings_revision: i64,
        objects: Vec<bytes::CleanupTarget>,
    },
}

/// Run one exact due ticket. Stale/no-longer-eligible and permanently held
/// tickets return a bounded outcome. No external effect occurs in this turn.
pub async fn closed_turn(store: &Store, project: &str, task: &str) -> Result<Value, Error> {
    for attempt in 0..=1 {
        let (mut read, _) = store.begin(Lane::Snapshot).await?;
        let snapshot = read_token(&mut read).await?;
        let plan = observe(&mut read, project, task).await;
        read.commit().await?;
        let plan = match plan {
            Ok(Some(plan)) => plan,
            Ok(None) => return Ok(json!({"state":"skipped"})),
            Err(Fault::Rule(code, _)) => return record_refusal(store, project, task, code).await,
            Err(Fault::Store(error)) => return Err(error),
        };
        let (mut db, _) = store.begin(Lane::Write).await?;
        if matches!(plan, ClosedPlan::Purge) {
            // Upload publication holds the shared project removal fence.
            lock_removal(&mut db, project).await?;
        }
        if !validate_snapshot(&mut db, project, &snapshot).await? {
            db.rollback().await?;
            if attempt == 0 {
                continue;
            }
            return record_refusal(store, project, task, "fenced_by_concurrent_write").await;
        }
        let (action, result, events, wake) = match plan {
            ClosedPlan::Purge => {
                match purge::plan(
                    &mut db,
                    project,
                    task,
                    store.identity().incarnation,
                    true,
                    None,
                )
                .await
                {
                    Ok(plan) => {
                        match purge::apply(&mut db, project, &plan, "system:ticket_cleanup", None)
                            .await
                        {
                            Ok((data, event, wake)) => ("purge", data, vec![event], wake),
                            Err(Fault::Store(error)) => return Err(error),
                            Err(Fault::Rule(code, _)) => {
                                return Ok(json!({"state":"retained","reason":code}));
                            }
                        }
                    }
                    Err(Fault::Rule(code @ purge::DEFERRED_PREVIEW_REFERENCES, _)) => (
                        "defer",
                        json!({"state":"deferred","reason":code}),
                        Vec::new(),
                        false,
                    ),
                    Err(Fault::Rule(code, _)) => {
                        db.rollback().await?;
                        return record_refusal(store, project, task, code).await;
                    }
                    Err(Fault::Store(error)) => return Err(error),
                }
            }
            ClosedPlan::Done {
                task,
                settings_revision,
                objects,
            } => {
                let details = json!({"task_revision":task.revision,"settings_revision":settings_revision,"cleanup_policy_version":2});
                let receipt = match bytes::enqueue(
                    &mut db,
                    project,
                    &task.id,
                    "done_evidence",
                    details,
                    &objects,
                )
                .await
                {
                    Ok(data) => data,
                    Err(Fault::Store(error)) => return Err(error),
                    Err(Fault::Rule(code, _)) => {
                        return Ok(json!({"state":"retained","reason":code}));
                    }
                };
                let wake = receipt["state"] == "queued";
                ("done_evidence", receipt, Vec::new(), wake)
            }
        };
        passes::record(&mut db, project, task, action, &result)
            .await
            .map_err(store_error)?;
        mark_semantic(&mut db).await?;
        finish_transaction(db, events, wake).await?;
        return Ok(result);
    }
    unreachable!("the second preparation always returns")
}

async fn record_refusal(
    store: &Store,
    project: &str,
    task: &str,
    reason: &str,
) -> Result<Value, Error> {
    let mut tx = store.begin(Lane::Write).await?.0;
    sqlx::query("SELECT singleton FROM checklist.epic_reference_fence WHERE singleton FOR SHARE")
        .fetch_one(&mut *tx)
        .await?;
    lock_work(&mut tx, project).await?;
    let outcome = json!({"state":"retained","reason":reason});
    passes::record(&mut tx, project, task, "keep", &outcome)
        .await
        .map_err(store_error)?;
    tx.commit().await?;
    Ok(outcome)
}

fn store_error(fault: Fault) -> Error {
    match fault {
        Fault::Store(error) => error,
        Fault::Rule(_, _) => Error::Conflict,
    }
}

async fn observe(
    db: &mut PgConnection,
    project: &str,
    task: &str,
) -> Result<Option<ClosedPlan>, Fault> {
    let due = sqlx::query_as::<_, DueTicket>(include_str!("due.sql"))
        .bind(project)
        .bind(Option::<&str>::None)
        .bind(Some(task))
        .bind(1_i64)
        .fetch_optional(&mut *db)
        .await?;
    let Some(due) = due else {
        return Ok(None);
    };
    if !due.done_evidence {
        return Ok(Some(ClosedPlan::Purge));
    }
    let task = ticket(db, project, task).await?;
    safe_ticket(db, project, &task, true).await?;
    let settings_revision: i64 =
        sqlx::query_scalar("SELECT settings_revision::bigint FROM checklist.projects WHERE id=$1")
            .bind(project)
            .fetch_one(&mut *db)
            .await?;
    let own = purge::exclusive(db, project, &task.id).await?;
    let objects = bytes::inventory(
        db,
        project,
        &task.id,
        bytes::ByteScope::Ticket(Some(&own)),
        None,
        None,
    )
    .await?;
    Ok(Some(ClosedPlan::Done {
        task,
        settings_revision,
        objects,
    }))
}
