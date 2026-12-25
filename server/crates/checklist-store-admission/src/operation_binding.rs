use super::{Caller, Command, Scope};
use crate::base::Error;
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

fn key(operation: Uuid) -> String {
    format!("operation-authority:{operation}")
}

fn identity(caller: Caller<'_>) -> Value {
    match caller {
        Caller::Issuer {
            id,
            kind,
            generation,
            authority_epoch,
            ..
        } => json!({
            "issuer": id,
            "kind": kind.as_str(),
            "generation": generation,
            "authority_epoch": authority_epoch
        }),
        Caller::Setup {
            authority_epoch, ..
        } => json!({
            "kind": "setup", "authority_epoch": authority_epoch
        }),
    }
}

/// Keep the exact submitting issuer separate from the operation's method
/// intent. Store no authenticator, token or proof in this record.
pub(super) async fn bind(
    db: &mut PgConnection,
    operation: Uuid,
    command: &Command<'_>,
    proofless_readmit: bool,
) -> Result<(), Error> {
    let updated = sqlx::query!(
        "INSERT INTO checklist.internal_receipts AS r
             (id,project_id,family,revision,subject_id,created_at,details)
         VALUES ($1,$2,'operation_authority',1,$3,clock_timestamp(),$4)
         ON CONFLICT (id) DO UPDATE SET revision = r.revision + 1, details = EXCLUDED.details, state = NULL
         WHERE r.family = EXCLUDED.family AND r.subject_id = EXCLUDED.subject_id
           AND r.project_id IS NOT DISTINCT FROM EXCLUDED.project_id
           AND r.details->'removes_content' = EXCLUDED.details->'removes_content'",
        key(operation),
        command.scope.project(),
        operation.to_string(),
        json!({
            "identity": identity(command.caller),
            "removes_content": command.removes_content,
            "proofless_readmit": proofless_readmit
        })
    )
    .execute(db)
    .await?;
    if updated.rows_affected() != 1 {
        return Err(Error::Conflict);
    }
    Ok(())
}

pub(super) async fn check(
    db: &mut PgConnection,
    operation: Uuid,
    caller: Caller<'_>,
    scope: Scope<'_>,
) -> Result<bool, Error> {
    sqlx::query_scalar!(
        r#"SELECT (details->>'removes_content')::boolean AS "removes_content?"
           FROM checklist.internal_receipts
           WHERE id = $1 AND subject_id = $2 AND family = 'operation_authority'
             AND project_id IS NOT DISTINCT FROM $3 AND details->'identity' = $4
           FOR UPDATE"#,
        key(operation),
        operation.to_string(),
        scope.project(),
        identity(caller)
    )
    .fetch_optional(db)
    .await?
    .flatten()
    .ok_or(Error::Unauthorized)
}

// Keep the lease epoch that actually started this operation. Reclaiming a
// worker job alone never establishes whether the previous run took effect.
pub(super) async fn record_start(
    db: &mut PgConnection,
    operation: Uuid,
    lease_epoch: i64,
) -> Result<(), Error> {
    let updated = sqlx::query!(
        "UPDATE checklist.internal_receipts SET state = $2, revision = revision + 1
         WHERE id = $1 AND family = 'operation_authority' AND state IS NULL",
        key(operation),
        lease_epoch.to_string()
    )
    .execute(db)
    .await?;
    if updated.rows_affected() != 1 {
        return Err(Error::Conflict);
    }
    Ok(())
}

/// The run that this lease started wrote nothing, so the operation can start once more.
pub(super) async fn forget_start(
    db: &mut PgConnection,
    operation: Uuid,
    lease_epoch: i64,
) -> Result<(), Error> {
    let updated = sqlx::query(
        "UPDATE checklist.internal_receipts SET state=NULL,revision=revision+1
         WHERE id=$1 AND family='operation_authority' AND state=$2",
    )
    .bind(key(operation))
    .bind(lease_epoch.to_string())
    .execute(db)
    .await?;
    if updated.rows_affected() != 1 {
        return Err(Error::Conflict);
    }
    Ok(())
}

pub(super) async fn started_under(
    db: &mut PgConnection,
    operation: Uuid,
    lease_epoch: i64,
) -> Result<bool, Error> {
    Ok(sqlx::query_scalar!(
        r#"SELECT EXISTS (
               SELECT FROM checklist.internal_receipts
               WHERE id = $1 AND family = 'operation_authority' AND state = $2
           ) AS "started_here!""#,
        key(operation),
        lease_epoch.to_string()
    )
    .fetch_one(db)
    .await?)
}

pub(super) async fn resume_exact(
    db: &mut PgConnection,
    operation: Uuid,
    lease_epoch: i64,
) -> Result<(), Error> {
    let changed = sqlx::query(
        "UPDATE checklist.internal_receipts SET state=$2,revision=revision+1
         WHERE id=$1 AND family='operation_authority' AND state IS NOT NULL AND state<>$2",
    )
    .bind(key(operation))
    .bind(lease_epoch.to_string())
    .execute(db)
    .await?;
    if changed.rows_affected() != 1 {
        return Err(Error::EffectRequiresReconciliation);
    }
    Ok(())
}
