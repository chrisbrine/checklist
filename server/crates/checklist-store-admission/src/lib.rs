mod payload;

pub use payload::{
    PayloadBinding, ReceiptBody, body_for_storage, read_live_command_payload,
    read_live_message_payload, read_raw_receipt_payload, read_receipt_payload, save_payload,
};

use checklist_store_core::Error;
use sqlx::PgConnection;
use uuid::Uuid;

pub async fn restore_operations(db: &mut PgConnection) -> Result<(), Error> {
    reconcile_operations(db, "OPERATION_RESTORED").await?;
    sqlx::query!(
        "UPDATE checklist.operations SET recoverable = false, revision = revision + 1
         WHERE recoverable"
    )
    .execute(db)
    .await?;
    Ok(())
}

/// The semantic-commit repair: settle the operations, then complete their open jobs. The
/// one-operation form appends `AND o.id = $1`; each form is its own statement, so both
/// plans probe an index (migration 070225) instead of a filter that defeats it.
const REPAIR_ALL: [&str; 2] = [
    include_str!("operations/repair_operations.sql"),
    include_str!("operations/repair_jobs.sql"),
];
const REPAIR_ONE: [&str; 2] = [
    concat!(
        include_str!("operations/repair_operations.sql"),
        "  AND o.id = $1"
    ),
    concat!(
        include_str!("operations/repair_jobs.sql"),
        "  AND o.id = $1"
    ),
];

/// Settle operations whose command is semantically committed: one operation, or
/// every unsettled one.
pub async fn repair_semantic_commits(
    db: &mut PgConnection,
    id: Option<Uuid>,
) -> Result<u64, Error> {
    let [operations, jobs] = if id.is_some() { REPAIR_ONE } else { REPAIR_ALL };
    let repaired = execute_repair(&mut *db, operations, id).await?;
    execute_repair(db, jobs, id).await?;
    Ok(repaired)
}

async fn execute_repair(
    db: &mut PgConnection,
    sql: &'static str,
    id: Option<Uuid>,
) -> Result<u64, Error> {
    let query = sqlx::query(sql);
    let query = match id {
        Some(id) => query.bind(id),
        None => query,
    };
    Ok(query.execute(db).await?.rows_affected())
}

pub async fn reconcile_operations(db: &mut PgConnection, code: &str) -> Result<(), Error> {
    reconcile_selected(db, code, &[]).await
}

pub async fn reconcile_selected(
    db: &mut PgConnection,
    code: &str,
    excluded: &[&str],
) -> Result<(), Error> {
    repair_semantic_commits(db, None).await?;
    sqlx::query(
        "WITH terminal AS (SELECT clock_timestamp() AS now)
         UPDATE checklist.operations o SET state = 'failed', revision = o.revision + 1,
             recoverable = ($1 = 'OPERATION_INTERRUPTED' AND NOT first_terminal
                 AND o.incarnation = i.incarnation AND o.method <> 't3_thread_start'),
             outcome_unknown = (o.outcome_unknown OR o.state = 'running'),
             interruption_code = $1, terminal_at = terminal.now,
             interruption_replay_until = terminal.now + interval '30 days'
         FROM checklist.installation i, terminal
         WHERE o.state IN ('queued','running') AND NOT (o.method=ANY($2::text[]))",
    )
    .bind(code)
    .bind(excluded)
    .execute(&mut *db)
    .await?;
    sqlx::query(
        "UPDATE checklist.worker_jobs j SET state = 'suspended', lease_owner = NULL,
             lease_until = NULL, last_error_code = $1
         FROM checklist.operations o
         WHERE j.kind = 'operation' AND j.state IN ('ready','leased')
           AND o.id = CASE WHEN pg_input_is_valid(j.target_id, 'uuid')
               AND j.target_id ~ '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
               THEN j.target_id::uuid END
           AND o.state IN ('failed','succeeded') AND NOT (o.method=ANY($2::text[]))",
    )
    .bind(code)
    .bind(excluded)
    .execute(db)
    .await?;
    Ok(())
}

mod work;

pub use work::{CommandOutcome, RemovalScope, Terminal, TransactionWork};

pub mod authority;
pub mod promotion;
pub mod proof;

mod command_store;
mod commands;
mod exhausted;
mod operation_binding;
mod operations;
pub mod queues;
pub mod receipt_projection;

pub use authority::{Access, Authorize, Caller, CommandScope, IssuerKind, Scope, check_caller};
pub use command_store::AdmissionStore;
pub use commands::{
    AddressLocator, BoundReceiptError, BoundReceiptQuery, BoundReceiptRead, Command,
    CommandAddress, Receipt, ReceiptOutcome, StatusLookup, expected_operation,
    find_command_address, hydrate_message_payload, hydrate_receipt_payload, is_pending_operation,
    locate_bound_address, lock_project_removal, lock_store_removal, map_hydration_error,
    owner_owns_command, read_status_in_tx, receipt_body_mut, recoverable_owner_command,
    status_commit_error, terminal_message_payload, verify_operation_locator,
    wrap_owned_status_error,
};
pub use operations::{
    Interruption, Operation, OperationRun, OperationState,
    restart::{UPLOAD_DRIVE_RENEWAL, commit_upload_drive, renew_upload_drive},
};
pub use proof::{Admission, CommandDigest, CommandId, DirectionProof};

use checklist_store_core as base;
use checklist_store_events as events;
