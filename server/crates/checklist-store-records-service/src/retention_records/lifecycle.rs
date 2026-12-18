use checklist_store_core::{Error, Lane, Primary, mark_semantic};
use checklist_store_events::finish_transaction;
use checklist_store_retention::retention_records::{
    bytes,
    lifecycle::{self, ClosedScan, ClosedTurn, PreviewCheck},
    lock_plan_inputs,
};
use checklist_store_retention_effects::{
    DueTicket, due_ticket_page, lock_project_removal, lock_removal,
};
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
    // A page with nothing exclusive at this snapshot never takes the corpus fence.
    let (mut snap, _) = store.begin(Lane::Snapshot).await?;
    let check = lifecycle::preview_retire_candidates(&mut snap, project, after).await?;
    snap.commit().await?;
    let page = match check {
        PreviewCheck::Done => return Ok((0, None)),
        PreviewCheck::AllShared(last) => return Ok((0, Some(last))),
        PreviewCheck::Retirable(page) => page,
    };
    let (mut db, _) = store.begin(Lane::Write).await?;
    let result = lifecycle::retire_cleanup_previews(&mut db, project, after, &page).await?;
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
    let Some(scan) = due(store, project, task, lease).await? else {
        return Ok(json!({"state":"skipped"}));
    };
    let (mut db, _) = store.begin(Lane::Write).await?;
    // Done evidence only needs the project removal fence; full purges also fence store removal.
    if scan.done_evidence {
        lock_project_removal(&mut db, project).await?;
    } else {
        lock_removal(&mut db, project).await?;
    }
    let ready = lock_plan_inputs(&mut db, project).await?;
    validate_closed_lease(&mut db, store.identity(), project, task, lease).await?;
    let incarnation = store.identity().incarnation;
    let turn = lifecycle::closed_turn(&mut db, project, task, incarnation, ready, &scan).await?;
    finish_closed_turn(db, turn, lease).await
}

/// Check at a snapshot, before the removal and corpus fences, that the ticket
/// is due, and make a due purge's store-wide receipt match there. A ticket
/// that is not due takes no fence.
async fn due(
    store: &Primary,
    project: &str,
    task: &str,
    lease: Option<&checklist_store_admission::queues::Lease>,
) -> Result<Option<ClosedScan>, Error> {
    let (mut snap, _) = store.begin(Lane::Snapshot).await?;
    let due = lifecycle::closed_due(&mut snap, project, task).await?;
    snap.commit().await?;
    if due.is_none() && lease.is_some() {
        let (mut db, _) = store.begin(Lane::Write).await?;
        validate_closed_lease(&mut db, store.identity(), project, task, lease).await?;
        db.commit().await?;
    }
    Ok(due)
}

async fn finish_closed_turn(
    mut db: sqlx::Transaction<'static, sqlx::Postgres>,
    turn: ClosedTurn,
    lease: Option<&checklist_store_admission::queues::Lease>,
) -> Result<Value, Error> {
    match turn {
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
