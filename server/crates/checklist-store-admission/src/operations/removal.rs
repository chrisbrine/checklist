//! What happens to a run that a removal of records overtook before it finished.

use super::super::operation_binding;
use super::start::{OperationRun, interrupt_reclaimed_run};
use super::{finish_operation_tx, retire_publication};
use crate::base::Error;
use crate::commands::CommandRow;
use crate::queues::{Lease, finish_lease};
use sqlx::{PgConnection, Postgres, Transaction};

/// End the run and return the refusal for its worker. Its result can hold what was removed, so
/// nothing of it is written. A command that the removal retired stays expired. A run that commits
/// only when it finishes has done nothing yet: it starts again on the records that remain. Any
/// other run may have committed a part, so its outcome is unknown.
pub(super) async fn end_removed_run(
    mut tx: Transaction<'static, Postgres>,
    command: &CommandRow,
    run: &OperationRun,
    lease: &Lease,
) -> Result<Error, Error> {
    let refusal = if command.expired {
        retire_publication(&mut tx, command, run.id).await?;
        finish_lease(&mut tx, lease).await?;
        Error::ResultExpired
    } else if run.commits_early {
        interrupt_reclaimed_run(&mut tx, run.id).await?;
        finish_lease(&mut tx, lease).await?;
        Error::Interrupted
    } else {
        queue_again(&mut tx, run, lease).await?;
        Error::Interrupted
    };
    finish_operation_tx(tx, Vec::new(), true).await?;
    Ok(refusal)
}

/// The caller holds the operation, its binding and its job. The attempt does not count, because
/// the work itself did not fail.
async fn queue_again(
    db: &mut PgConnection,
    run: &OperationRun,
    lease: &Lease,
) -> Result<(), Error> {
    sqlx::query(
        "UPDATE checklist.operations SET state='queued',revision=revision+1,started_at=NULL
         WHERE id=$1 AND state='running'",
    )
    .bind(run.id)
    .execute(&mut *db)
    .await?;
    operation_binding::forget_start(db, run.id, run.lease_epoch).await?;
    sqlx::query(
        "UPDATE checklist.worker_jobs SET state='ready',lease_owner=NULL,lease_until=NULL,
             available_at=clock_timestamp(),attempt_count=GREATEST(attempt_count-1,0)
         WHERE id=$1 AND state='leased' AND lease_epoch=$2",
    )
    .bind(lease.id)
    .bind(lease.epoch)
    .execute(db)
    .await?;
    Ok(())
}
