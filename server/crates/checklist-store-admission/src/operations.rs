use super::commands::{CommandRow, command_row, lock_publication, save_terminal};
use super::{
    Access, Authorize, Caller, Command, CommandId, ReceiptBody, RemovalScope, Scope, Terminal,
    TransactionWork, check_caller,
};
use crate::AdmissionStore;
use crate::base::{Error, Identity, Lane, mark_semantic};
use crate::events::finish_transaction;
use crate::queues::{Lease, finish_lease, lock_lease, queue_operation, require_live_lease};
#[cfg(feature = "difftest-fixture")]
use crate::reconcile_operations;
use crate::{reconcile_selected, repair_semantic_commits};
use serde_json::Value;
use sqlx::{Acquire, PgConnection};
use uuid::Uuid;

mod projection;
mod start;
mod terminal;

pub(super) use projection::project;
use terminal::{retire_publication, save_failure, set_succeeded};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Interruption {
    Interrupted,
    Restored,
}

#[derive(Debug, PartialEq)]
pub enum OperationState {
    Queued,
    Running,
    Succeeded(ReceiptBody),
    Failed(Terminal),
    Interrupted(Interruption),
}

#[derive(Debug, PartialEq)]
pub struct Operation {
    pub id: Uuid,
    pub revision: i64,
    pub state: OperationState,
    pub outcome_unknown: bool,
    pub recoverable: bool,
}

pub struct OperationRun {
    pub(crate) id: Uuid,
    pub(crate) revision: i64,
    pub(crate) lease_epoch: i64,
    pub intent: ReceiptBody,
}

impl OperationRun {
    pub fn id(&self) -> Uuid {
        self.id
    }
}

pub(super) struct OperationRow {
    id: Uuid,
    revision: i64,
    incarnation: Uuid,
    state: String,
    recoverable: bool,
    outcome_unknown: bool,
    error_command_id: Option<String>,
    interruption_code: Option<String>,
    interruption_expired: bool,
    intent: Option<Value>,
    intent_payload_id: Option<Uuid>,
    grant_generation: Option<i64>,
    captured_removal_epoch: Option<i64>,
}

pub(super) async fn row_by_command(
    db: &mut PgConnection,
    principal: &str,
    command_id: &str,
) -> Result<Option<OperationRow>, Error> {
    Ok(sqlx::query_as!(
        OperationRow,
        r#"SELECT id, revision::bigint AS "revision!", incarnation, state, recoverable,
                  outcome_unknown, error_command_id::text AS "error_command_id?",
                  interruption_code,
                  COALESCE(interruption_replay_until <= clock_timestamp(), false) AS "interruption_expired!",
                  intent::jsonb AS "intent?", intent_payload_id,
                  grant_generation::bigint AS "grant_generation?", captured_removal_epoch
           FROM checklist.operations WHERE principal = $1 AND command_id = $2 FOR UPDATE"#,
        principal,
        command_id
    )
    .fetch_optional(db)
    .await?)
}

pub(super) async fn enqueue(
    db: &mut PgConnection,
    command: &Command<'_>,
    identity: Identity,
    canonical: &str,
    epoch: i64,
    intent: &ReceiptBody,
) -> Result<Operation, Error> {
    let id = insert_operation(db, command, identity.incarnation, canonical, epoch, intent).await?;
    super::operation_binding::bind(db, id, command).await?;
    queue_operation(db, id, command.scope.project()).await?;
    Ok(Operation {
        id,
        revision: 1,
        state: OperationState::Queued,
        outcome_unknown: false,
        recoverable: false,
    })
}

async fn insert_operation(
    db: &mut PgConnection,
    command: &Command<'_>,
    incarnation: Uuid,
    canonical: &str,
    epoch: i64,
    intent: &ReceiptBody,
) -> Result<Uuid, Error> {
    let id = Uuid::new_v4();
    let (inline, payload) = intent.split();
    sqlx::query!(
        "INSERT INTO checklist.operations
            (id,principal,command_id,project_id,method,revision,grant_generation,incarnation,
             intent_digest,state,removal_scope,captured_removal_epoch,intent,intent_payload_id,created_at)
         VALUES ($1,$2,$3,$4,$5,1,$6,$7,$8,'queued',$9,$10,$11,$12,clock_timestamp())",
        id,
        command.caller.principal(),
        canonical,
        command.scope.project(),
        command.method,
        command.scope.grant_generation(),
        incarnation,
        command.digest.bytes(),
        command.removal_scope.as_str(),
        epoch,
        inline,
        payload
    )
    .execute(db)
    .await?;
    Ok(id)
}

pub(super) async fn try_readmit(
    db: &mut PgConnection,
    store: &AdmissionStore,
    command: &Command<'_>,
    id: CommandId,
    canonical: &CommandRow,
    removal_epoch: i64,
) -> Result<Option<Operation>, Error> {
    let Some(row) = row_by_command(db, &canonical.principal, &canonical.command_id).await? else {
        return Ok(None);
    };
    if row.state != "failed" || !row.recoverable || row.incarnation != store.identity.incarnation {
        return Ok(None);
    }
    let repaired = repair_semantic_commits(db, Some(row.id)).await?;
    if repaired > 0 {
        return Ok(None);
    }
    if canonical.expired {
        return Err(Error::ResultExpired);
    }
    // Evaluate the current projection first. An expired error remains expired
    // even if the caller can produce its original proof.
    let current = project(db, row, canonical).await?;
    store
        .admission_key
        .verify(store.identity, &canonical.principal, id, command.proof)?;
    let revision = sqlx::query_scalar!(
        r#"UPDATE checklist.operations SET state = 'queued', revision = revision + 1,
               grant_generation = $2, captured_removal_epoch = $3, terminal_at = NULL,
               started_at = NULL, recoverable = false, interruption_code = NULL,
               interruption_replay_until = NULL
           WHERE id = $1 AND removal_scope = $4 RETURNING revision::bigint AS "revision!""#,
        current.id,
        command.scope.grant_generation(),
        removal_epoch,
        command.removal_scope.as_str()
    )
    .fetch_optional(&mut *db)
    .await?
    .ok_or(Error::Conflict)?;
    super::operation_binding::bind(db, current.id, command).await?;
    queue_operation(db, current.id, canonical.project_id.as_deref()).await?;
    Ok(Some(Operation {
        id: current.id,
        revision,
        state: OperationState::Queued,
        outcome_unknown: current.outcome_unknown,
        recoverable: false,
    }))
}

struct Address {
    principal: String,
    command_id: String,
    method: String,
    removal_scope: String,
    removes_content: bool,
}

async fn resolve(db: &mut PgConnection, id: Uuid, project: Option<&str>) -> Result<Address, Error> {
    sqlx::query_as!(
        Address,
        r#"SELECT o.principal::text AS "principal!", o.command_id::text AS "command_id!",
                  o.method, o.removal_scope,
                  COALESCE((r.details->>'removes_content')::boolean,false) AS "removes_content!"
           FROM checklist.operations o
           LEFT JOIN checklist.internal_receipts r ON r.id = 'operation-authority:' || o.id::text
             AND r.family = 'operation_authority' AND r.subject_id = o.id::text
           WHERE o.id = $1 AND o.project_id IS NOT DISTINCT FROM $2"#,
        id,
        project
    )
    .fetch_optional(db)
    .await?
    .ok_or(Error::NotFound)
}

async fn run_authority(
    db: &mut PgConnection,
    policy: &impl Authorize,
    caller: Caller<'_>,
    scope: Scope<'_>,
    epoch: i64,
    address: &Address,
) -> Result<i64, Error> {
    if address.principal != caller.principal() {
        return Err(Error::NotFound);
    }
    let removal = match address.removal_scope.as_str() {
        "store" => RemovalScope::Store,
        "project" => RemovalScope::Project,
        _ => return Err(Error::Conflict),
    };
    let captured = lock_publication(db, removal, scope.project(), address.removes_content).await?;
    if policy.prepares_new() {
        policy.prepare_new(db).await?;
    }
    check_caller(db, epoch, caller, scope).await?;
    policy
        .authorize(
            db,
            caller,
            scope,
            Access::RunOperation {
                method: &address.method,
            },
        )
        .await?;
    Ok(captured)
}

impl AdmissionStore {
    /// Publish one worker result. Recheck both the lease and the captured
    /// removal epoch before the callback can write any domain state.
    pub async fn finish_operation<F>(
        &self,
        authority: (Caller<'_>, Scope<'_>),
        run: &OperationRun,
        lease: &Lease,
        policy: &impl Authorize,
        apply: F,
    ) -> Result<(), Error>
    where
        F: for<'db> AsyncFnOnce(&'db mut PgConnection) -> Result<TransactionWork<Terminal>, Error>,
    {
        let (caller, scope) = authority;
        let (mut tx, command, row) = self
            .lock_running_operation(caller, scope, run, lease, policy)
            .await?;
        let mut attempt = tx.begin().await?;
        let work = apply(&mut attempt).await?;
        let (events, wake_jobs) = match work.outcome {
            outcome @ Terminal::Success(_) => {
                attempt.commit().await?;
                save_terminal(
                    &mut tx,
                    &command.principal,
                    &command.command_id,
                    &outcome,
                    work.protected_refcount,
                )
                .await?;
                set_succeeded(&mut tx, run.id).await?;
                mark_semantic(&mut tx).await?;
                (work.events, work.wake_jobs)
            }
            Terminal::Failure { code, body } => {
                attempt.rollback().await?;
                save_failure(&mut tx, &command, &row, &code, body.as_ref()).await?;
                (Vec::new(), false)
            }
        };
        finish_lease(&mut tx, lease).await?;
        finish_transaction(tx, events, wake_jobs).await
    }

    pub async fn stage_running_operation<T>(
        &self,
        authority: (Caller<'_>, Scope<'_>),
        run: &OperationRun,
        lease: &Lease,
        policy: &impl Authorize,
        stage: impl for<'db> AsyncFnOnce(&'db mut PgConnection) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let (caller, scope) = authority;
        let (mut tx, _, _) = self
            .lock_running_operation(caller, scope, run, lease, policy)
            .await?;
        let result = stage(&mut tx).await?;
        require_live_lease(&mut tx, lease).await?;
        tx.commit().await?;
        Ok(result)
    }

    async fn lock_running_operation(
        &self,
        caller: Caller<'_>,
        scope: Scope<'_>,
        run: &OperationRun,
        lease: &Lease,
        policy: &impl Authorize,
    ) -> Result<
        (
            sqlx::Transaction<'static, sqlx::Postgres>,
            CommandRow,
            OperationRow,
        ),
        Error,
    > {
        let (mut tx, installation) = self.begin(Lane::Write).await?;
        let address = resolve(&mut tx, run.id, scope.project()).await?;
        let epoch = run_authority(
            &mut tx,
            policy,
            caller,
            scope,
            installation.authority_epoch,
            &address,
        )
        .await?;
        let command = command_row(&mut tx, &address.principal, &address.command_id)
            .await?
            .ok_or(Error::NotFound)?;
        let row = row_by_command(&mut tx, &address.principal, &address.command_id)
            .await?
            .ok_or(Error::NotFound)?;
        if row.state != "running"
            || run.lease_epoch != lease.epoch
            || row.revision != run.revision
            || row.incarnation != self.identity.incarnation
            || row.grant_generation != scope.grant_generation()
        {
            return Err(Error::LeaseLost);
        }
        if super::operation_binding::check(&mut tx, run.id, caller, scope).await?
            != address.removes_content
        {
            return Err(Error::Conflict);
        }
        check_operation_lease(&mut tx, self.identity, lease, run.id).await?;
        if command.expired || row.captured_removal_epoch != Some(epoch) {
            retire_publication(&mut tx, &command, run.id).await?;
            finish_lease(&mut tx, lease).await?;
            tx.commit().await?;
            return Err(Error::ResultExpired);
        }
        Ok((tx, command, row))
    }

    /// Use during startup after draining/fencing the previous worker runtime.
    #[cfg(feature = "difftest-fixture")]
    pub async fn restart_operations(&self) -> Result<(), Error> {
        let (mut tx, _) = self.primary.begin_maintenance(Some(Lane::Write)).await?;
        reconcile_operations(&mut tx, "OPERATION_INTERRUPTED").await?;
        tx.commit().await?;
        Ok(())
    }

    /// Reconcile only the runtime lanes whose previous writer has stopped.
    pub async fn restart_http_operations(&self) -> Result<(), Error> {
        let (mut tx, _) = self.primary.begin_maintenance(Some(Lane::Write)).await?;
        reconcile_selected(
            &mut tx,
            "OPERATION_INTERRUPTED",
            &[
                "backup_create",
                "backup_export",
                "backup_prune",
                "backup_prune_preview",
                "backup_incomplete_preview",
                "backup_incomplete_retire",
                "restore_create",
                "restore_preview",
                "media_round_delete",
                "review_evidence_add",
                "batch_review_record",
                "t3_thread_start",
            ],
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }
}

async fn check_operation_lease(
    db: &mut PgConnection,
    identity: Identity,
    lease: &Lease,
    operation: Uuid,
) -> Result<(), Error> {
    let job = lock_lease(db, identity, lease).await?;
    let canonical = operation.to_string();
    if job.kind != "operation" || job.target_id != canonical || job.dedupe_key != canonical {
        return Err(Error::LeaseLost);
    }
    Ok(())
}
