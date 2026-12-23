use super::super::operation_binding;
use super::{
    Address, OperationRow, OperationRun, check_operation_lease, resolve, row_by_command,
    run_authority,
};
use crate::AdmissionStore;
use crate::base::{Error, Identity, Lane};
use crate::commands::command_row;
use crate::queues::{Lease, finish_lease, require_live_lease};
use crate::{Authorize, Caller, ReceiptBody, Scope};
use sqlx::PgConnection;
use uuid::Uuid;

struct StartOperation<'a> {
    id: Uuid,
    lease: &'a Lease,
    reconcile_original: bool,
}

impl AdmissionStore {
    /// Issue a permit only when transitioning a queued operation to running.
    /// A repeated start requires reconciliation. Use operation_get to observe the state.
    pub async fn start_operation(
        &self,
        caller: Caller<'_>,
        scope: Scope<'_>,
        id: Uuid,
        lease: &Lease,
        policy: &impl Authorize,
    ) -> Result<OperationRun, Error> {
        let start = StartOperation {
            id,
            lease,
            reconcile_original: false,
        };
        self.start_operation_in_lane(caller, scope, policy, start)
            .await
    }

    /// The composed worker can take over an explicitly resumable workflow.
    /// Each such handler reconciles its persisted original state before applying.
    pub async fn start_resumable_operation(
        &self,
        caller: Caller<'_>,
        scope: Scope<'_>,
        id: Uuid,
        lease: &Lease,
        policy: &impl Authorize,
    ) -> Result<OperationRun, Error> {
        let start = StartOperation {
            id,
            lease,
            reconcile_original: true,
        };
        self.start_operation_in_lane(caller, scope, policy, start)
            .await
    }

    async fn start_operation_in_lane(
        &self,
        caller: Caller<'_>,
        scope: Scope<'_>,
        policy: &impl Authorize,
        start: StartOperation<'_>,
    ) -> Result<OperationRun, Error> {
        let StartOperation {
            id,
            lease,
            reconcile_original,
        } = start;
        let (mut tx, installation) = self.begin(Lane::Write).await?;
        let address = resolve(&mut tx, id, scope.project()).await?;
        run_authority(
            &mut tx,
            policy,
            caller,
            scope,
            installation.authority_epoch,
            &address,
        )
        .await?;
        let row = lock_start_row(&mut tx, self.identity, &address, caller, scope, id).await?;
        check_operation_lease(&mut tx, self.identity, lease, id).await?;
        let running = row.state == "running";
        let resuming = running && reconcile_original && allows_resume(&address.method);
        if running && operation_binding::started_under(&mut tx, id, lease.epoch).await? {
            return Err(Error::EffectRequiresReconciliation);
        }
        if running && !resuming {
            interrupt_reclaimed_run(&mut tx, id).await?;
            finish_lease(&mut tx, lease).await?;
            crate::events::finish_transaction(tx, Vec::new(), true).await?;
            return Err(Error::EffectRequiresReconciliation);
        }
        let intent = operation_intent(row.intent, row.intent_payload_id)?;
        let revision = record_operation_start(
            &mut tx,
            lease,
            resuming,
            &address.method,
            (id, row.revision),
        )
        .await?;
        require_live_lease(&mut tx, lease).await?;
        tx.commit().await?;
        Ok(OperationRun {
            id,
            revision,
            lease_epoch: lease.epoch,
            intent,
        })
    }
}

fn operation_intent(
    inline: Option<serde_json::Value>,
    payload: Option<Uuid>,
) -> Result<ReceiptBody, Error> {
    match (inline, payload) {
        (Some(value), None) => Ok(ReceiptBody::Inline(value)),
        (None, Some(id)) => Ok(ReceiptBody::Payload(id)),
        _ => Err(Error::Conflict),
    }
}

async fn lock_start_row(
    db: &mut PgConnection,
    identity: Identity,
    address: &Address,
    caller: Caller<'_>,
    scope: Scope<'_>,
    id: Uuid,
) -> Result<OperationRow, Error> {
    let command = command_row(db, &address.principal, &address.command_id)
        .await?
        .ok_or(Error::NotFound)?;
    let row = row_by_command(db, &address.principal, &address.command_id)
        .await?
        .ok_or(Error::NotFound)?;
    if command.expired
        || !matches!(row.state.as_str(), "queued" | "running")
        || row.incarnation != identity.incarnation
        || row.grant_generation != scope.grant_generation()
    {
        return Err(Error::Conflict);
    }
    if operation_binding::check(db, id, caller, scope).await? != address.removes_content {
        return Err(Error::Conflict);
    }
    Ok(row)
}

fn allows_resume(method: &str) -> bool {
    matches!(
        method,
        "backup_create"
            | "backup_prune"
            | "backup_incomplete_retire"
            | "media_round_delete"
            | "review_evidence_add"
    )
}

async fn mark_running(db: &mut PgConnection, operation: Uuid) -> Result<i64, Error> {
    sqlx::query_scalar!(
        r#"UPDATE checklist.operations SET state = 'running', revision = revision + 1,
                   started_at = clock_timestamp()
               WHERE id = $1 AND state = 'queued' RETURNING revision::bigint AS "revision!""#,
        operation
    )
    .fetch_optional(db)
    .await?
    .ok_or(Error::Conflict)
}

/// A round deletion waits for the earlier ones of its project, and each of those advances the
/// removal epoch. It has read nothing before it starts, so the epoch at its start is the one that
/// its result must still match at the end.
async fn capture_removal_epoch(db: &mut PgConnection, id: Uuid) -> Result<(), Error> {
    sqlx::query(
        "UPDATE checklist.operations o SET captured_removal_epoch=f.epoch
         FROM checklist.project_removal_fences f
         WHERE o.id=$1 AND o.removal_scope='project' AND f.project_id=o.project_id",
    )
    .bind(id)
    .execute(db)
    .await?;
    Ok(())
}

async fn interrupt_reclaimed_run(db: &mut PgConnection, id: Uuid) -> Result<(), Error> {
    sqlx::query!(
        "WITH terminal AS (SELECT clock_timestamp() AS now)
         UPDATE checklist.operations SET state = 'failed', revision = revision + 1,
             recoverable = NOT first_terminal, outcome_unknown = true,
             interruption_code = 'OPERATION_INTERRUPTED',
             terminal_at = terminal.now, interruption_replay_until = terminal.now + interval '30 days'
         FROM terminal WHERE id = $1",
        id
    )
    .execute(db)
    .await?;
    Ok(())
}

async fn record_operation_start(
    db: &mut PgConnection,
    lease: &Lease,
    resuming: bool,
    method: &str,
    (id, revision): (Uuid, i64),
) -> Result<i64, Error> {
    if resuming {
        operation_binding::resume_exact(db, id, lease.epoch).await?;
        return Ok(revision);
    }
    operation_binding::record_start(db, id, lease.epoch).await?;
    if method == "media_round_delete" {
        capture_removal_epoch(db, id).await?;
    }
    mark_running(db, id).await
}
