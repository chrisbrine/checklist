use super::super::operation_binding;
use super::{Address, OperationRow, check_operation_lease, resolve, row_by_command, run_authority};
use crate::AdmissionStore;
use crate::base::{Error, Identity, Lane};
use crate::commands::command_row;
use crate::queues::{Lease, finish_lease, require_live_lease};
use crate::{Authorize, Caller, ReceiptBody, Scope};
use sqlx::PgConnection;
use uuid::Uuid;

pub struct OperationRun {
    pub(crate) id: Uuid,
    pub(crate) revision: i64,
    pub(crate) lease_epoch: i64,
    /// Its handler can commit a part of its work before it finishes.
    pub(super) commits_early: bool,
    pub intent: ReceiptBody,
}

impl OperationRun {
    pub fn id(&self) -> Uuid {
        self.id
    }
}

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
        let removal_epoch = run_authority(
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
        let revision =
            record_operation_start(&mut tx, lease, resuming, removal_epoch, (id, row.revision))
                .await?;
        require_live_lease(&mut tx, lease).await?;
        tx.commit().await?;
        Ok(OperationRun {
            id,
            revision,
            lease_epoch: lease.epoch,
            commits_early: reconcile_original,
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

/// An operation has read nothing before it starts, so the epoch at its start is the one that its
/// result must still match at the end. A removal while it waited does not end it: a removal that
/// touches the records it names retires the command itself (`receipts::retire`).
async fn capture_removal_epoch(db: &mut PgConnection, id: Uuid, epoch: i64) -> Result<(), Error> {
    sqlx::query(
        "UPDATE checklist.operations SET captured_removal_epoch=$2
         WHERE id=$1 AND captured_removal_epoch IS DISTINCT FROM $2",
    )
    .bind(id)
    .bind(epoch)
    .execute(db)
    .await?;
    Ok(())
}

pub(super) async fn interrupt_reclaimed_run(db: &mut PgConnection, id: Uuid) -> Result<(), Error> {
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
    removal_epoch: i64,
    (id, revision): (Uuid, i64),
) -> Result<i64, Error> {
    if resuming {
        operation_binding::resume_exact(db, id, lease.epoch).await?;
        return Ok(revision);
    }
    operation_binding::record_start(db, id, lease.epoch).await?;
    capture_removal_epoch(db, id, removal_epoch).await?;
    mark_running(db, id).await
}
