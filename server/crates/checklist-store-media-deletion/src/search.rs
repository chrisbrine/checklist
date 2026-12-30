//! The search for the answers that a deletion retires, before it takes a fence.

use super::journal::{self, Prepared};
use super::{
    Fault, MAX_ROWS, MAX_TOTAL_BYTES, Owned, ReceiptScan, capture, history, prepare, rule,
};
use serde_json::Value;
use sqlx::PgConnection;

/// `Scanning` when `receipts` needs another slice. The next call goes on with it before it reads
/// the round again.
pub async fn prepare_deletion(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
    own: (&str, &str),
    receipts: &mut ReceiptScan,
) -> Result<Prepared, Fault> {
    if !receipts.resume(db).await? {
        return Ok(Prepared::Scanning);
    }
    if let Some(job) = journal::resume_requested(db, project, args).await? {
        let keys = journal_keys(db, &job).await?;
        let keys = keys.iter().map(String::as_str).collect::<Vec<_>>();
        let covered = receipts.cover(db, project, &keys).await?;
        return Ok(if covered {
            Prepared::Resume
        } else {
            Prepared::Scanning
        });
    }
    let plan = prepare(db, project, args, own, receipts).await?;
    Ok(plan.map_or(Prepared::Scanning, |plan| Prepared::New(Box::new(plan))))
}

/// The history of a new deletion, once the search has covered its members.
pub(super) async fn history(
    db: &mut PgConnection,
    (project, receipts): (&str, &mut ReceiptScan),
    members: &[(&str, &str)],
    own: (&str, &str),
    imports: &[&str],
) -> Result<Option<history::Plan>, Fault> {
    let keys = members.iter().map(|(id, _)| *id).collect::<Vec<_>>();
    if !receipts.cover(db, project, &keys).await? {
        return Ok(None);
    }
    history::plan(db, (project, receipts), members, own, imports)
        .await
        .map(Some)
}

/// The identities that a published deletion removes.
pub(super) async fn journal_keys(db: &mut PgConnection, job: &str) -> Result<Vec<String>, Fault> {
    Ok(sqlx::query_scalar(
        "SELECT id::text FROM checklist.media_deletion_journal_members WHERE job_id=$1 AND target
         UNION SELECT entry->>0 FROM checklist.storage_job_items
         CROSS JOIN LATERAL jsonb_array_elements(descriptor->'members') entry
         WHERE job_id=$1 AND section='delete_members'",
    )
    .bind(job)
    .fetch_all(db)
    .await?)
}

pub(super) fn check_size(owned: &[Owned], capture: &capture::Inventory) -> Result<(), Fault> {
    let rows = owned.len() + capture.records.len() + capture.attachments.len();
    let bytes = owned
        .iter()
        .map(|row| row.bytes)
        .chain(capture.records.iter().map(|row| row.bytes))
        .chain(capture.attachments.iter().map(|row| row.bytes))
        .sum::<i64>();
    if rows > MAX_ROWS as usize || bytes > MAX_TOTAL_BYTES {
        return Err(rule("CLEANUP_INVENTORY_LIMIT"));
    }
    Ok(())
}
