mod budget;
pub use budget::KeyBudget;

use checklist_store_core::{Error, Lane, Primary, mark_semantic};
use checklist_store_events::finish_transaction;
pub use checklist_store_retention::retention_records::LIMIT as PURGE_LIMIT;
pub use checklist_store_retention::retention_records::lifecycle::{
    ClosedScan, PreviewCheck, SharedPreviews,
};
use checklist_store_retention::retention_records::{
    bytes,
    lifecycle::{self, ClosedTurn, PurgePrecheck},
    lock_plan_inputs,
};
pub use checklist_store_retention_effects::purge_scan::{PurgeReceiptScan, TicketTarget};
use checklist_store_retention_effects::{
    DueTicket, due_ticket_page, lock_project_removal, lock_removal, purge_lookahead_ids,
};
use serde_json::{Value, json};
use std::collections::HashSet;

pub struct ReadyPurgeTicket {
    pub task_id: String,
    pub keys: Vec<String>,
    pub preview_targets: HashSet<String>,
}

pub struct PrecheckedBatch {
    pub blocked: HashSet<String>,
    pub ready: Vec<ReadyPurgeTicket>,
}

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

pub async fn purge_lookahead_tickets(
    store: &Primary,
    project: &str,
    lookahead_secs: i64,
    limit: i64,
    after: &str,
) -> Result<Vec<String>, Error> {
    let (mut tx, _) = store.begin(Lane::Snapshot).await?;
    let found = purge_lookahead_ids(&mut tx, project, lookahead_secs, limit, after).await?;
    tx.commit().await?;
    Ok(found)
}

pub async fn precheck_purge_batch(
    store: &Primary,
    project: &str,
    task_ids: &[String],
    max_ready: usize,
    budget: KeyBudget,
) -> Result<PrecheckedBatch, Error> {
    let (mut tx, _) = store.begin(Lane::Snapshot).await?;
    let mut blocked = HashSet::new();
    let mut ready = Vec::new();
    let mut total_keys = 0_usize;
    for task_id in task_ids {
        let precheck = match lifecycle::precheck_purge_ticket(&mut tx, project, task_id).await {
            Ok(found) => found,
            Err(error) if blocked.is_empty() && ready.is_empty() => {
                let _ = tx.rollback().await;
                return Err(error);
            }
            Err(_) => {
                let _ = tx.rollback().await;
                return Ok(PrecheckedBatch { blocked, ready });
            }
        };
        let PurgePrecheck::Ready {
            keys,
            preview_targets,
        } = precheck
        else {
            blocked.insert(task_id.clone());
            continue;
        };
        let next_total = total_keys.saturating_add(keys.len());
        if ready.len() >= max_ready || !budget.fits(ready.is_empty(), next_total) {
            break;
        }
        total_keys = next_total;
        ready.push(ReadyPurgeTicket {
            task_id: task_id.clone(),
            keys,
            preview_targets,
        });
    }
    tx.commit().await?;
    Ok(PrecheckedBatch { blocked, ready })
}

pub async fn prescan_shared_previews(
    store: &Primary,
    targets: HashSet<String>,
) -> Result<Option<SharedPreviews>, Error> {
    let (mut tx, _) = store.begin(Lane::Snapshot).await?;
    let scan = lifecycle::prescan_shared_previews(&mut tx, targets).await?;
    tx.commit().await?;
    Ok(scan)
}

pub async fn narrow_shared_overflow(
    store: &Primary,
    project: &str,
    task: &str,
    scan: &mut ClosedScan,
) -> Result<(), Error> {
    let (mut tx, _) = store.begin(Lane::Snapshot).await?;
    scan.narrow_overflow(&mut tx, project, task).await?;
    tx.commit().await?;
    Ok(())
}

pub enum ProjectRetentionProbe {
    Empty,
    DueTickets(Vec<DueTicket>),
    Previews(PreviewCheck),
}

pub async fn probe_project_retention(
    db: &mut sqlx::PgConnection,
    project: &str,
) -> Result<ProjectRetentionProbe, Error> {
    let due = due_ticket_page(&mut *db, project, None).await?;
    if !due.is_empty() {
        return Ok(ProjectRetentionProbe::DueTickets(due));
    }
    match lifecycle::preview_retire_candidates(db, project, None).await? {
        PreviewCheck::Done => Ok(ProjectRetentionProbe::Empty),
        check => Ok(ProjectRetentionProbe::Previews(check)),
    }
}

pub async fn finish_preview_check(
    store: &Primary,
    project: &str,
    after: Option<&str>,
    check: PreviewCheck,
) -> Result<(usize, Option<String>), Error> {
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

pub async fn retire_cleanup_previews(
    store: &Primary,
    project: &str,
    after: Option<&str>,
) -> Result<(usize, Option<String>), Error> {
    // A page with nothing exclusive at this snapshot never takes the corpus fence.
    let (mut snap, _) = store.begin(Lane::Snapshot).await?;
    let check = lifecycle::preview_retire_candidates(&mut snap, project, after).await?;
    snap.commit().await?;
    finish_preview_check(store, project, after, check).await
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
    for attempt in 0..2 {
        let Some(scan) = due(store, project, task, lease).await? else {
            return Ok(json!({"state":"skipped"}));
        };
        if let Some(value) = execute_closed_turn(store, project, task, lease, &scan).await? {
            return Ok(value);
        }
        if attempt == 1 {
            return Ok(json!({"state":"skipped"}));
        }
    }
    Ok(json!({"state":"skipped"}))
}

/// Run one due ticket with a prebuilt `ClosedScan` (shared sweep scan or
/// blocked precheck). If a prechecked blocker cleared before the fence, drops
/// the fences and falls back to one clean unfenced prescan.
pub async fn closed_turn_prepared(
    store: &Primary,
    project: &str,
    task: &str,
    scan: ClosedScan,
) -> Result<Value, Error> {
    if let Some(value) = execute_closed_turn(store, project, task, None, &scan).await? {
        return Ok(value);
    }
    closed_turn_bound(store, project, task, None).await
}

async fn execute_closed_turn(
    store: &Primary,
    project: &str,
    task: &str,
    lease: Option<&checklist_store_admission::queues::Lease>,
    scan: &ClosedScan,
) -> Result<Option<Value>, Error> {
    let (mut db, _) = store.begin(Lane::Write).await?;
    // Done evidence only needs the project removal fence; full purges also fence store removal.
    if scan.done_evidence() {
        lock_project_removal(&mut db, project).await?;
    } else {
        lock_removal(&mut db, project).await?;
    }
    let ready = lock_plan_inputs(&mut db, project).await?;
    validate_closed_lease(&mut db, store.identity(), project, task, lease).await?;
    let incarnation = store.identity().incarnation;
    let turn = lifecycle::closed_turn(&mut db, project, task, incarnation, ready, scan).await?;
    if matches!(turn, ClosedTurn::NeedsPrescan) {
        db.rollback().await?;
        return Ok(None);
    }
    finish_closed_turn(db, turn, lease).await.map(Some)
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
        ClosedTurn::Skip | ClosedTurn::NeedsPrescan => {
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
