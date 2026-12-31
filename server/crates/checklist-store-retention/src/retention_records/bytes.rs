//! Exact object targets. Admission must also prove the independent backup
//! bytes and verified Trash copy through the object lifecycle.

mod inventory;
mod jobs;
mod prescan;
mod recheck;
mod references;

pub(super) use inventory::inventory;
pub(super) use prescan::extend_ticket_object_targets;
pub use prescan::{RecheckScan, prescan_recheck};
pub use recheck::{ExactRecheck, recheck_ticket_item, recheck_with_scan};
pub(super) use recheck::{compatibility_recheck_error, recheck};

use super::{preview_refs, purge};
use checklist_store_core::{Error, lock_record_order};
use checklist_store_projects::Fault;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::HashSet;
use uuid::Uuid;

pub use checklist_store_retention_effects::CleanupTarget;

pub(super) enum ByteScope<'a> {
    Archive,
    Ticket(Option<&'a purge::Exclusive>),
}

#[derive(sqlx::FromRow)]
struct InventoryRow {
    included: bool,
    #[sqlx(flatten)]
    target: CleanupTarget,
    object_key: String,
}

async fn require_archive_backup(
    db: &mut PgConnection,
    object: Uuid,
    target: &CleanupTarget,
) -> Result<(), Error> {
    let has_backup: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM checklist.backup_objects b JOIN checklist.cleanup_backup_generations g
           ON g.id=b.backup_id WHERE b.object_id=$1 AND b.size=$2 AND b.sha256=decode($3,'hex'))
           OR checklist.object_sealed_backup_exists($1,$2,decode($3,'hex'))",
    )
    .bind(object)
    .bind(target.size)
    .bind(&target.sha256)
    .fetch_one(db)
    .await?;
    if !has_backup {
        return Err(Error::CleanupBackupRequired);
    }
    Ok(())
}

pub(super) async fn enqueue(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    cause: &str,
    details: Value,
    items: &[CleanupTarget],
) -> Result<Value, Fault> {
    let archive = cause == "archive";
    let id = Uuid::new_v4().to_string();
    let selected = items
        .iter()
        .try_fold(0_i64, |sum, item| sum.checked_add(item.size))
        .ok_or_else(|| Fault::code("CLEANUP_INVENTORY_LIMIT"))?;
    let summary = summarize(items);
    let pending = summary["pending_count"].as_i64().ok_or(Error::Conflict)?;
    let retained = items
        .iter()
        .filter(|item| item.reason.is_some())
        .map(|item| item.size)
        .sum::<i64>();
    let kind = if archive {
        "archive_cleanup"
    } else {
        "ticket_object_delete"
    };
    let state = if pending > 0 { "queued" } else { "completed" };
    let not_before = sqlx::query_scalar::<_, String>(
        "SELECT (clock_timestamp() + CASE WHEN $1 THEN interval '30 seconds' ELSE interval '0' END)::text",
    ).bind(archive).fetch_one(&mut *db).await?;
    let mut details = details;
    details["not_before"] = json!(not_before);
    lock_record_order(db).await?;
    let receipt: Value = sqlx::query_scalar(
        "INSERT INTO checklist.storage_jobs
         (id,project_id,task_id,cause,revision,kind,state,created_at,updated_at,completed_at,
          selected_bytes,retained_bytes,cleared_bytes,item_count,processed_count,details,summary)
         VALUES ($1,$2,$3,$4,1,$5,$6,clock_timestamp(),clock_timestamp(),
                 CASE WHEN $6='completed' THEN clock_timestamp() END,$7,$8,0,$9,$10,$11,$12)
         RETURNING jsonb_build_object('id',id,'state',state,'cause',cause,'revision',revision,
             'project_id',project_id,'task_id',task_id,'not_before',details->'not_before',
             'selected_logical_original_bytes',selected_bytes,'summary',summary)",
    )
    .bind(&id)
    .bind(project)
    .bind(task)
    .bind(cause)
    .bind(kind)
    .bind(state)
    .bind(selected)
    .bind(retained)
    .bind(items.len() as i64)
    .bind(items.len() as i64 - pending)
    .bind(details)
    .bind(summary)
    .fetch_one(&mut *db)
    .await?;
    jobs::enqueue_items(db, &id, items).await?;
    if pending > 0 {
        enqueue_worker(db, project, &id, &not_before).await?;
    }
    Ok(receipt)
}

pub async fn enqueue_worker(
    db: &mut PgConnection,
    project: &str,
    id: &str,
    not_before: &str,
) -> Result<(), Error> {
    sqlx::query(
        "INSERT INTO checklist.worker_jobs(id,kind,dedupe_key,project_id,target_id,state,available_at)
         VALUES ($1,'retention_bytes',$2,$3,$2,'ready',$4::text::timestamptz)
         ON CONFLICT (kind,dedupe_key) DO UPDATE SET
            state='ready',available_at=EXCLUDED.available_at,attempt_count=0,
            last_error_code=NULL,lease_owner=NULL,lease_until=NULL
         WHERE worker_jobs.state IN ('complete','failed','suspended')",
    ).bind(Uuid::new_v4()).bind(id).bind(project).bind(not_before).execute(db).await?;
    Ok(())
}

pub(super) fn summarize(items: &[CleanupTarget]) -> Value {
    let mut pending = (0_i64, 0_i64);
    let mut retained = (0_i64, 0_i64);
    let mut reasons = std::collections::BTreeMap::<&str, (i64, i64)>::new();
    for item in items {
        if let Some(reason) = item.reason.as_deref() {
            retained.0 += 1;
            retained.1 = retained.1.saturating_add(item.size);
            let entry = reasons.entry(reason).or_default();
            entry.0 += 1;
            entry.1 = entry.1.saturating_add(item.size);
        } else {
            pending.0 += 1;
            pending.1 = pending.1.saturating_add(item.size);
        }
    }
    let reasons: serde_json::Map<String, Value> = reasons
        .into_iter()
        .map(|(reason, (count, bytes))| (reason.into(), json!({"count":count,"bytes":bytes})))
        .collect();
    json!({
        "pending_count":pending.0,"pending_bytes":pending.1,
        "retained_count":retained.0,"retained_bytes":retained.1,"retained_reasons":reasons,
        "already_missing_count":0,"already_missing_bytes":0,"removed_count":0,"removed_bytes":0,
        "physical_reclamation":"unmeasured",
    })
}

/// Called from the verified-backup publishing wake. A bounded turn re-arms
/// completed jobs only for newly covered, exact backup-only holds. The item
/// is still checked against all current protection in the byte worker.
pub async fn requeue_backup_waiters(
    db: &mut PgConnection,
    proof_order: i64,
    limit: u8,
) -> Result<u64, Error> {
    let rows: Vec<(String, String)> = sqlx::query_as(include_str!("backup_waiters.sql"))
        .bind(proof_order)
        .bind(i64::from(limit))
        .fetch_all(&mut *db)
        .await?;
    if !rows.is_empty() {
        let worker_ids: Vec<Uuid> = (0..rows.len()).map(|_| Uuid::new_v4()).collect();
        let (projects, ids): (Vec<&str>, Vec<&str>) = rows
            .iter()
            .map(|(project, id)| (project.as_str(), id.as_str()))
            .unzip();
        sqlx::query(include_str!("requeue_waiters.sql"))
            .bind(&worker_ids)
            .bind(&projects)
            .bind(&ids)
            .execute(&mut *db)
            .await?;
    }
    Ok(rows.len() as u64)
}
