use super::LIMIT;
use crate::{Error, projects::Fault};
use serde::Serialize;
use sqlx::PgConnection;
use uuid::Uuid;

#[derive(Serialize, sqlx::FromRow)]
pub(super) struct Candidate {
    principal: String,
    command_id: String,
    protected: bool,
}

/// The immutable linked operation supplies the private error's original scope.
/// Ambiguous or missing historical bindings fall back to the store scope.
pub(super) async fn select(
    db: &mut PgConnection,
    project: &str,
    needles: &[String],
) -> Result<Vec<Candidate>, Fault> {
    let rows = sqlx::query_as::<_, Candidate>(
        "SELECT c.principal::text,c.command_id::text, c.protected_refcount>0 AS protected
         FROM checklist.commands c
         LEFT JOIN checklist.operations slot ON (slot.principal,slot.error_command_id)=(c.principal,c.command_id)
         LEFT JOIN checklist.operations canonical
           ON (canonical.principal,canonical.command_id)=(c.principal,c.command_id)
         LEFT JOIN checklist.payloads payload ON payload.id=c.payload_id
         WHERE c.state IN ('succeeded','failed')
           AND (
             ((c.receipt_kind='operation_error' OR c.method='import_preview'
                 OR ((canonical.id IS NOT NULL OR COALESCE(c.method,'') = ANY(ARRAY[
                     'backup_create','restore_create','restore_preview','backup_prune_preview','backup_prune',
                     'backup_incomplete_preview','backup_incomplete_retire','import_commit','import_rollback',
                     'export_project','media_intake_preview','media_round_delete','task_purge','task_purge_preview'
                 ])) AND COALESCE(payload.bytes,octet_length(c.result::text)) > 4194304))
              AND CASE
                 WHEN slot.id IS NOT NULL THEN slot.removal_scope='store' OR slot.project_id=$1
                 WHEN canonical.id IS NOT NULL AND c.receipt_kind='command'
                      AND canonical.method=c.method
                      AND canonical.project_id IS NOT DISTINCT FROM c.project_id
                      AND ((canonical.intent_digest IS NOT NULL AND canonical.intent_digest=c.digest)
                         OR (canonical.legacy_intent_digest IS NOT NULL
                             AND canonical.legacy_intent_digest=c.legacy_digest))
                    THEN canonical.removal_scope='store' OR canonical.project_id=$1
                 ELSE true END)
             OR checklist.retention_references(c.result,$2)
             OR (c.payload_id IS NOT NULL AND COALESCE(
                    checklist.retention_references(checklist.retention_receipt_payload(c.payload_id),$2),true))
           )
         ORDER BY c.principal,c.command_id LIMIT $3",
    ).bind(project).bind(needles).bind(LIMIT + 1).fetch_all(db).await?;
    if rows.len() as i64 > LIMIT {
        return Err(Fault::code("PURGE_LIMIT"));
    }
    if rows.iter().any(|row| row.protected) {
        return Err(Fault::code("PURGE_RECEIPT_PROTECTED"));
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

/// Shared with the round deletion component. Call with store then project
/// removal locks held, in the same transaction as private visibility retirement.
pub async fn advance_removal(db: &mut PgConnection, project: &str) -> Result<(), Error> {
    sqlx::query("UPDATE checklist.store_removal_fence SET epoch=epoch+1 WHERE singleton")
        .execute(&mut *db)
        .await?;
    let result = sqlx::query(
        "UPDATE checklist.project_removal_fences SET epoch=epoch+1 WHERE project_id=$1",
    )
    .bind(project)
    .execute(&mut *db)
    .await?;
    if result.rows_affected() != 1 {
        return Err(Error::NotFound);
    }
    sqlx::query(
        "UPDATE checklist.installation SET event_window_epoch=event_window_epoch+1 WHERE singleton",
    )
    .execute(&mut *db)
    .await?;

    Ok(())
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
