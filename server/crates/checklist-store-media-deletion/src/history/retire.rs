use super::Entry;
use checklist_store_core::Error;
use checklist_store_media_authoring::Fault;
use sqlx::PgConnection;
use uuid::Uuid;

pub(super) async fn retire_commands(
    db: &mut PgConnection,
    entries: &[Entry],
    receipt_id: Option<&str>,
) -> Result<(), Fault> {
    let commands = entries
        .iter()
        .filter(|entry| entry.kind == "command")
        .collect::<Vec<_>>();
    if commands.is_empty() {
        return Ok(());
    }
    let principals = commands
        .iter()
        .map(|entry| entry.principal.as_deref())
        .collect::<Vec<_>>();
    let ids = commands
        .iter()
        .map(|entry| entry.id.as_str())
        .collect::<Vec<_>>();
    let projections = commands
        .iter()
        .map(|entry| entry.terminal_operation)
        .collect::<Vec<_>>();
    let retired = sqlx::query(
        "UPDATE checklist.commands c SET
            state=CASE WHEN keys.project_result AND $4::text IS NOT NULL THEN c.state ELSE 'expired' END,
            result=CASE WHEN keys.project_result AND $4::text IS NOT NULL THEN
              CASE WHEN c.state='succeeded' THEN '{\"result_redacted\":true}'::jsonb
              ELSE jsonb_strip_nulls(jsonb_build_object('result_redacted',true,
                'retryable',CASE WHEN jsonb_typeof(body.value->'retryable')='boolean' THEN body.value->'retryable' END,
                'command_outcome',CASE WHEN body.value->>'command_outcome' IN ('unknown','rejected')
                  THEN body.value->>'command_outcome' END)) END
            END,
            payload_id=NULL,
            media_redaction_job_id=CASE WHEN keys.project_result THEN $4 END
         FROM unnest($1::text[],$2::text[],$3::bool[]) keys(principal,id,project_result)
         JOIN checklist.commands old ON (old.principal,old.command_id)=(keys.principal,keys.id)
         LEFT JOIN LATERAL (SELECT COALESCE(old.result::jsonb,checklist.retention_receipt_payload(old.payload_id)) AS value
             WHERE old.state='failed' AND keys.project_result AND $4::text IS NOT NULL) body ON true
         WHERE (c.principal,c.command_id)=(keys.principal,keys.id)
           AND c.state IN ('succeeded','failed') AND c.protected_refcount=0",
    )
    .bind(principals)
    .bind(ids)
    .bind(projections)
    .bind(receipt_id)
    .execute(db)
    .await?;
    if retired.rows_affected() != commands.len() as u64 {
        return Err(Error::Conflict.into());
    }
    Ok(())
}

pub(super) async fn retire_operations(
    db: &mut PgConnection,
    operations: &[&str],
    receipt_id: Option<&str>,
) -> Result<(), Fault> {
    if let Some(receipt_id) = receipt_id {
        sqlx::query(
            "UPDATE checklist.commands c SET media_redaction_job_id=$2
             FROM checklist.operations o
             WHERE o.id=ANY($1::text[]::uuid[]) AND o.interruption_code IS NOT NULL
               AND o.method<>'media_round_delete' AND (c.principal,c.command_id)=(o.principal,o.command_id)",
        )
        .bind(operations)
        .bind(receipt_id)
        .execute(&mut *db)
        .await?;
    }
    sqlx::query(include_str!("retire_preview_commands.sql"))
        .bind(operations)
        .execute(&mut *db)
        .await?;
    sqlx::query(include_str!("retire_preview_jobs.sql"))
        .bind(operations)
        .execute(&mut *db)
        .await?;
    sqlx::query(include_str!("retire_operations.sql"))
        .bind(operations)
        .bind(receipt_id)
        .execute(db)
        .await?;
    Ok(())
}

/// Check this after common receipt authorization, under the same removal fence
/// as the projection. A published journal expires every linked slot at once.
pub async fn check_deletion_projection(
    db: &mut PgConnection,
    principal: &str,
    command_id: &str,
) -> Result<(), Error> {
    let published = sqlx::query_scalar(
        "SELECT EXISTS (
            SELECT FROM checklist.commands c
            JOIN checklist.storage_jobs j ON j.id=c.media_redaction_job_id
            WHERE c.principal=$1 AND j.state NOT IN ('preparing','deleting')
              AND (c.command_id=$2 OR EXISTS (
                SELECT FROM checklist.operations o
                WHERE (o.principal,o.command_id,o.error_command_id)=($1,$2,c.command_id)
                  AND o.state='failed' AND o.interruption_code IS NULL))
         )",
    )
    .bind(principal)
    .bind(command_id)
    .fetch_one(db)
    .await?;
    if published {
        Err(Error::ResultExpired)
    } else {
        Ok(())
    }
}

pub(crate) async fn discard_unreferenced_payloads(
    db: &mut PgConnection,
    payloads: &[Uuid],
) -> Result<(), Fault> {
    if !payloads.is_empty() {
        sqlx::query("SELECT checklist.discard_media_payloads($1)")
            .bind(payloads)
            .execute(db)
            .await?;
    }
    Ok(())
}
