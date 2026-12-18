use super::{LIMIT, snapshot_state};
use checklist_store_core::Error;
use checklist_store_projects::Fault;
pub(super) use checklist_store_retention_effects::advance_removal;
use serde::Serialize;
use sqlx::PgConnection;
use std::collections::HashSet;
use uuid::Uuid;

#[derive(Serialize, sqlx::FromRow)]
pub(super) struct Candidate {
    principal: String,
    command_id: String,
    protected: bool,
}

const ALL: &str = concat!(
    include_str!("receipts_all.sql"),
    include_str!("receipts_match.sql")
);
const SINCE: &str = concat!(
    include_str!("receipts_since.sql"),
    include_str!("receipts_match.sql")
);

/// A receipt match made at a snapshot before the corpus fence: the oldest
/// transaction that snapshot could not see, the keys it matched, the receipts
/// it found, and whether the scan stopped early at `LIMIT + 1` (`PURGE_LIMIT`).
pub(super) struct ReceiptScan {
    horizon: String,
    snapshot: String,
    keys: HashSet<String>,
    matched: Vec<(String, String)>,
    pub(super) overflowed: bool,
}

/// Commands per statement of a store-wide match, so that no statement of a
/// large store reaches the statement timeout.
const PAGE: i64 = 5_000;

/// Match every receipt in the store against `keys` at the caller's snapshot,
/// before the corpus fence. A protected receipt does not refuse here; the
/// proof under the fence rereads it. If matches exceed `LIMIT`, keep the
/// first `LIMIT + 1` keys (`overflowed = true`) so the fenced proof can confirm
/// `PURGE_LIMIT` via the indexed `write_xid` check without rescanning `commands`.
pub(super) async fn prescan(
    db: &mut PgConnection,
    project: &str,
    keys: &[String],
) -> Result<ReceiptScan, Fault> {
    let (horizon, snapshot) = snapshot_state(db).await?;
    let (rows, overflowed) = all_pages(db, project, keys).await?;
    Ok(ReceiptScan {
        horizon,
        snapshot,
        keys: keys.iter().cloned().collect(),
        matched: rows
            .into_iter()
            .map(|row| (row.principal, row.command_id))
            .collect(),
        overflowed,
    })
}

/// The receipts a purge of `needles` expires. With an `earlier` match that
/// covered every needle, only the receipts that can differ from it are
/// reread; see `receipts_since.sql`. When `earlier` overflowed `LIMIT` on a
/// subset of `needles`, confirm `PURGE_LIMIT` using the indexed `write_xid`
/// check without rescanning the full `commands` table under the fence.
pub(super) async fn select(
    db: &mut PgConnection,
    project: &str,
    needles: &[String],
    earlier: Option<&ReceiptScan>,
) -> Result<Vec<Candidate>, Fault> {
    if let Some(scan) = earlier.filter(|scan| scan.overflowed) {
        let needle_set: HashSet<&str> = needles.iter().map(String::as_str).collect();
        if scan
            .keys
            .iter()
            .all(|key| needle_set.contains(key.as_str()))
            && overflow_still_holds(db, scan).await?
        {
            return Err(Fault::code("PURGE_LIMIT"));
        }
    }
    let rows = match earlier
        .filter(|scan| !scan.overflowed && needles.iter().all(|key| scan.keys.contains(key)))
    {
        Some(scan) => since(db, project, needles, scan).await?,
        None => {
            let (rows, overflowed) = all_pages(db, project, needles).await?;
            if overflowed {
                return Err(Fault::code("PURGE_LIMIT"));
            }
            rows
        }
    };
    if rows.iter().any(|row| row.protected) {
        return Err(Fault::code("PURGE_RECEIPT_PROTECTED"));
    }
    Ok(rows)
}

/// Check via `commands_write_xid_idx` and `operations_write_xid_idx` whether
/// more than `LIMIT` of the prescanned matching receipts remain untouched since
/// `scan.horizon`. Because commands and operations are never deleted and
/// payloads are immutable while referenced, untouched matches still match.
async fn overflow_still_holds(db: &mut PgConnection, scan: &ReceiptScan) -> Result<bool, Fault> {
    let recent: Vec<(String, String)> = sqlx::query_as(include_str!("receipts_recent.sql"))
        .bind(&scan.horizon)
        .bind(LIMIT + 1)
        .bind(&scan.snapshot)
        .fetch_all(&mut *db)
        .await?;
    if recent.len() as i64 > LIMIT {
        return Ok(false);
    }
    let touched: HashSet<(&str, &str)> = recent
        .iter()
        .map(|(principal, id)| (principal.as_str(), id.as_str()))
        .collect();
    let unchanged = scan
        .matched
        .iter()
        .filter(|(principal, id)| !touched.contains(&(principal.as_str(), id.as_str())))
        .count();
    Ok(unchanged as i64 > LIMIT)
}

/// Every matching receipt, one page of `PAGE` commands per statement. A
/// repeatable-read caller sees one snapshot across the pages.
async fn all_pages(
    db: &mut PgConnection,
    project: &str,
    needles: &[String],
) -> Result<(Vec<Candidate>, bool), Fault> {
    let mut rows = Vec::new();
    let mut after: Option<(String, String)> = None;
    loop {
        let (from_principal, from_id) = after.clone().unzip();
        let end: Option<(String, String)> = sqlx::query_as(
            "SELECT principal::text,command_id::text FROM checklist.commands
             WHERE $1::text IS NULL OR (principal,command_id) > ($1::text COLLATE \"C\",$2::text COLLATE \"C\")
             ORDER BY principal,command_id OFFSET $3 LIMIT 1",
        )
        .bind(&from_principal)
        .bind(&from_id)
        .bind(PAGE - 1)
        .fetch_optional(&mut *db)
        .await?;
        let (to_principal, to_id) = end.clone().unzip();
        let page = sqlx::query_as::<_, Candidate>(ALL)
            .bind(project)
            .bind(needles)
            .bind(LIMIT + 1)
            .bind(&from_principal)
            .bind(&from_id)
            .bind(&to_principal)
            .bind(&to_id)
            .fetch_all(&mut *db)
            .await?;
        rows.extend(page);
        if rows.len() as i64 > LIMIT {
            rows.truncate((LIMIT + 1) as usize);
            return Ok((rows, true));
        }
        if end.is_none() {
            return Ok((rows, false));
        }
        after = end;
    }
}

/// The current matches among the receipts that can differ from `scan`.
async fn since(
    db: &mut PgConnection,
    project: &str,
    needles: &[String],
    scan: &ReceiptScan,
) -> Result<Vec<Candidate>, Fault> {
    let (principals, ids): (Vec<&str>, Vec<&str>) = scan
        .matched
        .iter()
        .map(|(principal, id)| (principal.as_str(), id.as_str()))
        .unzip();
    let rows = sqlx::query_as::<_, Candidate>(SINCE)
        .bind(project)
        .bind(needles)
        .bind(LIMIT + 1)
        .bind(&scan.horizon)
        .bind(&principals)
        .bind(&ids)
        .fetch_all(db)
        .await?;
    if rows.len() as i64 > LIMIT {
        return Err(Fault::code("PURGE_LIMIT"));
    }
    Ok(rows)
}

pub(super) async fn retire(
    db: &mut PgConnection,
    rows: &[Candidate],
    projections: &[Uuid],
    snapshots: &[Uuid],
) -> Result<u64, Error> {
    // Preview-only runs have no external effect to reconcile. Reserve the
    // command ID and settle the exact run before clearing its input.
    sqlx::query(
        "UPDATE checklist.commands c SET state='expired',result=NULL,payload_id=NULL
         FROM checklist.operations o WHERE o.id=ANY($1) AND o.state IN ('queued','running')
           AND (c.principal,c.command_id)=(o.principal,o.command_id) AND c.state='accepted'",
    )
    .bind(projections)
    .execute(&mut *db)
    .await?;
    sqlx::query(
        "UPDATE checklist.worker_jobs j SET state='complete',lease_owner=NULL,lease_until=NULL
         FROM checklist.operations o WHERE o.id=ANY($1) AND o.state IN ('queued','running')
           AND j.kind='operation' AND j.target_id=o.id::text AND j.state IN ('ready','leased')",
    )
    .bind(projections)
    .execute(&mut *db)
    .await?;
    sqlx::query(
        "UPDATE checklist.operations SET state='failed',recoverable=false,revision=revision+1,
              interruption_code='OPERATION_INTERRUPTED',
              terminal_at=clock_timestamp(),interruption_replay_until=clock_timestamp()
         WHERE id=ANY($1) AND state IN ('queued','running')",
    )
    .bind(projections)
    .execute(&mut *db)
    .await?;

    // Expire a typed error only for an independently matched projection.
    // Removing a superseded private body cannot expire a content-free error.
    sqlx::query(
        "UPDATE checklist.operations
         SET interruption_replay_until=CASE WHEN interruption_code IS NULL THEN NULL
                  ELSE LEAST(interruption_replay_until,clock_timestamp()) END,
             recoverable=false,intent=NULL,intent_payload_id=NULL,revision=revision+1
         WHERE id=ANY($1) AND state IN ('succeeded','failed')",
    )
    .bind(projections)
    .execute(&mut *db)
    .await?;
    sqlx::query("DELETE FROM checklist.query_snapshots WHERE id=ANY($1)")
        .bind(snapshots)
        .execute(&mut *db)
        .await?;
    let principals: Vec<_> = rows.iter().map(|row| &row.principal).collect();
    let ids: Vec<_> = rows.iter().map(|row| &row.command_id).collect();
    let result = sqlx::query(
        "UPDATE checklist.commands c SET state='expired',result=NULL,payload_id=NULL
         FROM unnest($1::text[],$2::text[]) selected(principal,id)
         WHERE (c.principal,c.command_id)=(selected.principal,selected.id)
           AND c.state IN ('succeeded','failed') AND c.protected_refcount=0",
    )
    .bind(&principals)
    .bind(&ids)
    .execute(db)
    .await?;
    if result.rows_affected() != rows.len() as u64 {
        return Err(Error::Conflict);
    }
    Ok(result.rows_affected())
}

pub(super) async fn projections(
    db: &mut PgConnection,
    keys: &[String],
    current_command: Option<(&str, &str)>,
) -> Result<(Vec<Uuid>, Vec<Uuid>), Fault> {
    let (current_principal, current_id) = current_command.unzip();
    let operations: Vec<(Uuid, bool)> = sqlx::query_as(
        "SELECT id,state IN ('queued','running') AND method NOT IN
              ('task_purge_preview','media_intake_preview','attachment_cleanup_preview') AS protected
         FROM checklist.operations
         WHERE ROW(principal,command_id) IS DISTINCT FROM ROW($3::text,$4::text)
           AND (intent IS NOT NULL OR intent_payload_id IS NOT NULL)
           AND (
              checklist.retention_references(intent,$1) OR
              (intent_payload_id IS NOT NULL AND COALESCE(checklist.retention_references(
                 checklist.retention_receipt_payload(intent_payload_id),$1),true)))
         ORDER BY id LIMIT $2",
    )
    .bind(keys)
    .bind(LIMIT + 1)
    .bind(current_principal)
    .bind(current_id)
    .fetch_all(&mut *db)
    .await?;
    let snapshots: Vec<(Uuid, bool)> = sqlx::query_as(
        "SELECT s.id, body IS NULL OR EXISTS (
             SELECT FROM checklist.operations o
             CROSS JOIN LATERAL (
                 SELECT COALESCE(o.intent::jsonb,checklist.retention_receipt_payload(o.intent_payload_id))
                           ->'_publication_pages' AS binding
             ) operation
             WHERE o.state IN ('queued','running') AND o.method='media_round_publish'
               AND operation.binding->>'scope'=encode(s.scope_sha256,'hex')
               AND operation.binding->>'query'=encode(s.query_sha256,'hex')
         ) AS protected
         FROM checklist.query_snapshots s
         CROSS JOIN LATERAL (SELECT checklist.retention_receipt_payload(s.payload_id) AS body) payload
         WHERE s.expires_at > statement_timestamp()
           AND COALESCE(checklist.retention_references(body,$1),true)
         ORDER BY s.id LIMIT $2",
    ).bind(keys).bind(LIMIT+1).fetch_all(db).await?;
    if operations.len() as i64 > LIMIT || snapshots.len() as i64 > LIMIT {
        return Err(Fault::code("PURGE_LIMIT"));
    }
    if operations.iter().any(|row| row.1) || snapshots.iter().any(|row| row.1) {
        return Err(Fault::code("PURGE_RECEIPT_PROTECTED"));
    }
    Ok((
        operations.into_iter().map(|row| row.0).collect(),
        snapshots.into_iter().map(|row| row.0).collect(),
    ))
}
