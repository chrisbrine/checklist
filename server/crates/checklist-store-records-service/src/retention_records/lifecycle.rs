use checklist_store_core::{Error, Lane, Primary, mark_semantic};
use checklist_store_events::finish_transaction;
use checklist_store_retention::retention_records::{
    bytes,
    lifecycle::{self, ClosedTurn},
    lock_plan_inputs,
};
use checklist_store_retention_effects::{DueTicket, due_ticket_page, lock_removal};
use serde_json::{Value, json};

/// Cursor used by the existing project round. Failed or held tickets never
/// prevent the caller from scanning the next page.
pub async fn due_tickets(
    store: &Primary,
    project: &str,
    after: Option<&str>,
) -> Result<Vec<DueTicket>, Error> {
    let (mut tx, _) = store.begin(Lane::Snapshot).await?;
    let found = due_ticket_page(&mut tx, project, after).await?;
    tx.commit().await?;
    Ok(found)
}

pub async fn retire_cleanup_previews(
    store: &Primary,
    project: &str,
    after: Option<&str>,
) -> Result<(usize, Option<String>), Error> {
    let (mut db, _) = store.begin(Lane::Write).await?;
    let result = lifecycle::retire_cleanup_previews(&mut db, project, after).await?;
    if result.0 != 0 {
        mark_semantic(&mut db).await?;
    }
    db.commit().await?;
    Ok(result)
}

/// Run one exact due ticket. Stale/no-longer-eligible and permanently held
/// tickets return a bounded outcome. No external effect occurs in this turn.
pub async fn closed_turn(store: &Primary, project: &str, task: &str) -> Result<Value, Error> {
    closed_turn_bound(store, project, task, None).await
}

pub async fn closed_turn_bound(
    store: &Primary,
    project: &str,
    task: &str,
    lease: Option<&checklist_store_admission::queues::Lease>,
) -> Result<Value, Error> {
    let (mut db, _) = store.begin(Lane::Write).await?;
    // Upload publication holds the shared project removal fence.
    lock_removal(&mut db, project).await?;
    let ready = lock_plan_inputs(&mut db, project).await?;
    validate_closed_lease(&mut db, store.identity(), project, task, lease).await?;
    match lifecycle::closed_turn(&mut db, project, task, store.identity().incarnation, ready)
        .await?
    {
        ClosedTurn::Skip => {
            db.commit().await?;
            Ok(json!({"state":"skipped"}))
        }
        ClosedTurn::Keep(result) => {
            if let Some(lease) = lease {
                checklist_store_admission::queues::require_live_lease(&mut db, lease).await?;
            }
            db.commit().await?;
            Ok(result)
        }
        ClosedTurn::Retained(result) => Ok(result),
        ClosedTurn::Applied {
            result,
            events,
            wake,
        } => {
            mark_semantic(&mut db).await?;
            if let Some(lease) = lease {
                checklist_store_admission::queues::require_live_lease(&mut db, lease).await?;
            }
            finish_transaction(db, events, wake).await?;
            Ok(result)
        }
    }
}

/// Re-arm completed jobs only for exact hold candidates covered by this backup.
pub async fn requeue_backup_waiters(
    store: &Primary,
    proof_order: i64,
    limit: u8,
) -> Result<u64, Error> {
    if proof_order <= 0 || !(1..=16).contains(&limit) {
        return Err(Error::InvalidInput);
    }
    let (mut db, _) = store.begin(Lane::Write).await?;
    let count = bytes::requeue_backup_waiters(&mut db, proof_order, limit).await?;
    finish_transaction(db, Vec::new(), count != 0).await?;
    Ok(count)
}

async fn validate_closed_lease(
    db: &mut sqlx::PgConnection,
    identity: checklist_store_core::Identity,
    project: &str,
    task: &str,
    lease: Option<&checklist_store_admission::queues::Lease>,
) -> Result<(), Error> {
    if let Some(lease) = lease {
        let job: checklist_store_admission::queues::LockedJob =
            checklist_store_admission::queues::lock_lease(db, identity, lease).await?;
        if job.kind != "closed_evidence"
            || job.project_id.as_deref() != Some(project)
            || job.target_id != task
        {
            return Err(Error::LeaseLost);
        }
    }

    Ok(())
}
