use super::LIMIT;
use checklist_store_core::Error;
use checklist_store_projects::Fault;
pub(super) use checklist_store_retention_effects::advance_removal;
use checklist_store_retention_effects::purge_scan::{PurgeReceiptScan, TicketReceiptScan};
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

const SINCE: &str = concat!(
    include_str!("receipts_since.sql"),
    include_str!("receipts_match.sql")
);

pub(super) struct ReceiptScan {
    horizon: String,
    snapshot: String,
    keys: HashSet<String>,
    matched: Vec<(String, String)>,
    pub(super) overflowed: bool,
}

impl ReceiptScan {
    pub(super) fn from_ticket_scan(scan: TicketReceiptScan) -> Self {
        let matched = scan.matched.into_iter().map(|(p, c, _)| (p, c)).collect();
        Self {
            horizon: scan.horizon,
            snapshot: scan.snapshot,
            keys: scan.keys,
            matched,
            overflowed: scan.overflowed,
        }
    }
}

pub(super) async fn prescan(
    db: &mut PgConnection,
    project: &str,
    keys: &[String],
) -> Result<ReceiptScan, Fault> {
    let scan = PurgeReceiptScan::scan_single(db, project, keys, LIMIT).await?;
    Ok(ReceiptScan::from_ticket_scan(scan))
}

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
            let scan = PurgeReceiptScan::scan_single(db, project, needles, LIMIT).await?;
            if scan.overflowed {
                return Err(Fault::code("PURGE_LIMIT"));
            }
            scan.matched
                .into_iter()
                .map(|(principal, command_id, protected)| Candidate {
                    principal,
                    command_id,
                    protected,
                })
                .collect()
        }
    };
    if rows.iter().any(|row| row.protected) {
        return Err(Fault::code("PURGE_RECEIPT_PROTECTED"));
    }
    Ok(rows)
}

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
        .filter(|(p, id)| !touched.contains(&(p.as_str(), id.as_str())))
        .count();
    Ok(unchanged as i64 > LIMIT)
}

async fn since(
    db: &mut PgConnection,
    project: &str,
    needles: &[String],
    scan: &ReceiptScan,
) -> Result<Vec<Candidate>, Fault> {
    let (principals, ids): (Vec<&str>, Vec<&str>) = scan
        .matched
        .iter()
        .map(|(p, id)| (p.as_str(), id.as_str()))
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
