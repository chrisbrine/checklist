use super::OperationRow;
use crate::ReceiptBody;
use crate::base::Error;
use crate::commands::CommandRow;
use crate::queues::{Lease, finish_lease};
use sqlx::{PgConnection, Postgres, Transaction};
use uuid::Uuid;

pub(crate) async fn set_succeeded(db: &mut PgConnection, id: Uuid) -> Result<(), Error> {
    sqlx::query!(
        "UPDATE checklist.operations SET state = 'succeeded', revision = revision + 1,
             recoverable = false, outcome_unknown = false, interruption_code = NULL,
             interruption_replay_until = NULL, terminal_at = clock_timestamp()
         WHERE id = $1",
        id
    )
    .execute(db)
    .await?;
    Ok(())
}

pub(crate) async fn save_failure(
    db: &mut PgConnection,
    canonical: &CommandRow,
    operation: &OperationRow,
    code: &str,
    body: Option<&ReceiptBody>,
) -> Result<(), Error> {
    let slot = operation
        .error_command_id
        .clone()
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    save_error_receipt(db, canonical, &slot, code, body).await?;
    sqlx::query!(
        "UPDATE checklist.operations SET state = 'failed', revision = revision + 1,
             error_command_id = $2, terminal_at = clock_timestamp(),
             recoverable = ($3 = 'BATCH_REVIEW_RETRY' AND revision = 2 AND NOT first_terminal)
         WHERE id = $1",
        operation.id,
        slot,
        code
    )
    .execute(db)
    .await?;
    Ok(())
}

/// End a run that a removal of records overtook, and return the refusal for its worker. A command
/// that the removal retired stays expired. Any other run may have read what was removed, so its
/// result is dropped before it wrote anything. The interruption names no record and has no private
/// error receipt, which the next purge in the project would expire with all the others.
pub(super) async fn end_removed_run(
    mut tx: Transaction<'static, Postgres>,
    command: &CommandRow,
    operation: &OperationRow,
    lease: &Lease,
) -> Result<Error, Error> {
    let refusal = if command.expired {
        retire_publication(&mut tx, command, operation.id).await?;
        Error::ResultExpired
    } else {
        sqlx::query(
            "WITH terminal AS (SELECT clock_timestamp() AS now)
             UPDATE checklist.operations SET state='failed',revision=revision+1,recoverable=false,
                 interruption_code='OPERATION_INTERRUPTED',terminal_at=terminal.now,
                 interruption_replay_until=terminal.now+interval '30 days'
             FROM terminal WHERE id=$1",
        )
        .bind(operation.id)
        .execute(&mut *tx)
        .await?;
        Error::Interrupted
    };
    finish_lease(&mut tx, lease).await?;
    finish_operation_tx(tx, Vec::new(), true).await?;
    Ok(refusal)
}

async fn save_error_receipt(
    db: &mut PgConnection,
    canonical: &CommandRow,
    slot: &str,
    code: &str,
    body: Option<&ReceiptBody>,
) -> Result<(), Error> {
    let (inline, payload) = body.map(ReceiptBody::split).unwrap_or_default();
    sqlx::query!(
        "INSERT INTO checklist.commands
            (principal,command_id,project_id,method,digest,legacy_digest,incarnation,
             admitted_at,terminal_at,replay_until,state,result,payload_id,outcome_code,receipt_kind)
         VALUES ($1,$2,$3,$4,$5,$6,$7,clock_timestamp(),clock_timestamp(),
                 clock_timestamp() + interval '30 days','failed',$8,$9,$10,'operation_error')
         ON CONFLICT (principal,command_id) DO UPDATE
         SET terminal_at = EXCLUDED.terminal_at, replay_until = EXCLUDED.replay_until,
             result = EXCLUDED.result, payload_id = EXCLUDED.payload_id, outcome_code = EXCLUDED.outcome_code
         WHERE commands.receipt_kind = 'operation_error' AND commands.state = 'failed'
           AND (commands.replay_until > clock_timestamp() OR commands.protected_refcount > 0)",
        canonical.principal,
        slot,
        canonical.project_id.as_deref(),
        canonical.method.as_deref(),
        canonical.digest.as_deref(),
        canonical.legacy_digest.as_deref(),
        canonical.incarnation,
        inline,
        payload,
        code
    )
    .execute(db)
    .await?;
    Ok(())
}

pub(crate) async fn retire_publication(
    db: &mut PgConnection,
    canonical: &CommandRow,
    operation: Uuid,
) -> Result<(), Error> {
    sqlx::query!(
        "UPDATE checklist.commands SET state = 'expired', result = NULL, payload_id = NULL
         WHERE principal = $1 AND command_id = $2",
        canonical.principal,
        canonical.command_id
    )
    .execute(&mut *db)
    .await?;
    sqlx::query!(
        "UPDATE checklist.operations SET state = 'failed', revision = revision + 1,
             recoverable = false, interruption_code = 'OPERATION_INTERRUPTED',
             terminal_at = clock_timestamp(), interruption_replay_until = clock_timestamp()
         WHERE id = $1",
        operation
    )
    .execute(db)
    .await?;
    Ok(())
}

pub(crate) async fn finish_operation_tx(
    tx: sqlx::Transaction<'static, sqlx::Postgres>,
    events: Vec<crate::events::EventDraft>,
    wake_jobs: bool,
) -> Result<(), Error> {
    let wake = wake_jobs || events.is_empty();
    crate::events::finish_transaction(tx, events, wake).await
}
