use super::commands::{
    CommandRow, command_row, lock_publication, lock_removal, project_receipt, save_terminal,
};
use super::{
    Access, Authorize, Caller, Command, CommandId, ReceiptBody, ReceiptOutcome, RemovalScope,
    Scope, Terminal, TransactionWork, check_caller,
};
use crate::base::{Error, Identity, Lane, Store, begin_exclusive, check_identity, mark_semantic};
use crate::events::finish_transaction;
use crate::queues::{Lease, finish_lease, lock_lease, queue_operation, require_live_lease};
use serde_json::Value;
use sqlx::{Acquire, PgConnection};
use uuid::Uuid;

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

pub(super) async fn project(
    db: &mut PgConnection,
    row: OperationRow,
    canonical: &CommandRow,
) -> Result<Operation, Error> {
    let state = match row.state.as_str() {
        "queued" if !canonical.expired => OperationState::Queued,
        "running" if !canonical.expired => OperationState::Running,
        "succeeded" => match canonical.projection()? {
            Terminal::Success(body) => OperationState::Succeeded(body),
            Terminal::Failure { .. } => return Err(Error::Conflict),
        },
        "failed" if row.interruption_code.is_some() => {
            if row.interruption_expired {
                return Err(Error::ResultExpired);
            }
            let code = match row.interruption_code.as_deref() {
                Some("OPERATION_INTERRUPTED") => Interruption::Interrupted,
                Some("OPERATION_RESTORED") => Interruption::Restored,
                _ => return Err(Error::Conflict),
            };
            OperationState::Interrupted(code)
        }
        "failed" => {
            let id = row.error_command_id.as_deref().ok_or(Error::Conflict)?;
            OperationState::Failed(private_error(db, &canonical.principal, id).await?)
        }
        _ if canonical.expired => return Err(Error::ResultExpired),
        _ => return Err(Error::Conflict),
    };
    Ok(Operation {
        id: row.id,
        revision: row.revision,
        state,
        outcome_unknown: row.outcome_unknown,
        recoverable: row.recoverable,
    })
}

async fn private_error(
    db: &mut PgConnection,
    principal: &str,
    id: &str,
) -> Result<Terminal, Error> {
    let row = sqlx::query!(
        r#"SELECT outcome_code, result::jsonb AS "result?", payload_id,
                  (state = 'expired' OR COALESCE(replay_until <= clock_timestamp()
                      AND protected_refcount = 0, false)) AS "expired!"
           FROM checklist.commands
           WHERE principal = $1 AND command_id = $2 AND receipt_kind = 'operation_error'
           FOR UPDATE"#,
        principal,
        id
    )
    .fetch_optional(db)
    .await?
    .ok_or(Error::Conflict)?;
    if row.expired {
        return Err(Error::ResultExpired);
    }
    Ok(Terminal::Failure {
        code: row.outcome_code.ok_or(Error::Conflict)?,
        body: match (row.result, row.payload_id) {
            (Some(value), None) => Some(ReceiptBody::Inline(value)),
            (None, Some(id)) => Some(ReceiptBody::Payload(id)),
            (None, None) => None,
            _ => return Err(Error::Conflict),
        },
    })
}

pub(super) async fn enqueue(
    db: &mut PgConnection,
    command: &Command<'_>,
    identity: Identity,
    canonical: &str,
    epoch: i64,
    intent: &ReceiptBody,
) -> Result<Operation, Error> {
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
        identity.incarnation,
        command.digest.bytes(),
        command.removal_scope.as_str(),
        epoch,
        inline,
        payload
    )
    .execute(&mut *db)
    .await?;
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

pub(super) async fn try_readmit(
    db: &mut PgConnection,
    store: &Store,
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

impl Store {
    /// Observe an operation. This path never readmits it.
    pub async fn operation_get(
        &self,
        caller: Caller<'_>,
        scope: Scope<'_>,
        id: Uuid,
        policy: &impl Authorize,
    ) -> Result<Operation, Error> {
        let (mut tx, installation) = self.begin(Lane::Read).await?;
        lock_removal(&mut tx, RemovalScope::Store, None, false).await?;
        if scope.project().is_some() {
            lock_removal(&mut tx, RemovalScope::Project, scope.project(), false).await?;
        }
        check_caller(&mut tx, installation.authority_epoch, caller, scope).await?;
        let address = resolve(&mut tx, id, scope.project()).await?;
        if address.principal != caller.principal() {
            return Err(Error::NotFound);
        }
        policy
            .authorize(
                &mut tx,
                caller,
                scope,
                Access::Receipt {
                    method: &address.method,
                },
            )
            .await?;
        let canonical = command_row(&mut tx, &address.principal, &address.command_id)
            .await?
            .ok_or(Error::NotFound)?;
        let receipt = project_receipt(&mut tx, canonical).await?;
        tx.commit().await?;
        match receipt.outcome {
            ReceiptOutcome::Operation(operation) => Ok(operation),
            _ => Err(Error::Conflict),
        }
    }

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
        self.start_operation_in_lane(caller, scope, id, lease, policy, false).await
    }

    /// The composed worker can take over an explicitly resumable workflow.
    /// Each such handler reconciles its persisted original state before applying.
    pub(crate) async fn start_resumable_operation(
        &self,
        caller: Caller<'_>,
        scope: Scope<'_>,
        id: Uuid,
        lease: &Lease,
        policy: &impl Authorize,
    ) -> Result<OperationRun, Error> {
        self.start_operation_in_lane(caller, scope, id, lease, policy, true).await
    }

    async fn start_operation_in_lane(
        &self,
        caller: Caller<'_>,
        scope: Scope<'_>,
        id: Uuid,
        lease: &Lease,
        policy: &impl Authorize,
        reconcile_original: bool,
    ) -> Result<OperationRun, Error> {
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
        let command = command_row(&mut tx, &address.principal, &address.command_id)
            .await?
            .ok_or(Error::NotFound)?;
        let row = row_by_command(&mut tx, &address.principal, &address.command_id)
            .await?
            .ok_or(Error::NotFound)?;
        if command.expired
            || !matches!(row.state.as_str(), "queued" | "running")
            || row.incarnation != self.identity.incarnation
            || row.grant_generation != scope.grant_generation()
        {
            return Err(Error::Conflict);
        }
        if super::operation_binding::check(&mut tx, id, caller, scope).await?
            != address.removes_content
        {
            return Err(Error::Conflict);
        }
        check_operation_lease(&mut tx, self.identity, lease, id).await?;
        let resuming = row.state == "running" && reconcile_original && matches!(
            address.method.as_str(), "backup_create" | "backup_prune" | "backup_incomplete_retire"
            | "media_round_delete" | "review_evidence_add"
        );
        if row.state == "running" {
            if super::operation_binding::started_under(&mut tx, id, lease.epoch).await? {
                return Err(Error::EffectRequiresReconciliation);
            }
            if !resuming {
                interrupt_reclaimed_run(&mut tx, id).await?;
                finish_lease(&mut tx, lease).await?;
                tx.commit().await?;
                return Err(Error::EffectRequiresReconciliation);
            }
        }
        let intent = match (row.intent, row.intent_payload_id) {
            (Some(value), None) => ReceiptBody::Inline(value),
            (None, Some(id)) => ReceiptBody::Payload(id),
            _ => return Err(Error::Conflict),
        };
        if resuming {
            super::operation_binding::resume_exact(&mut tx, id, lease.epoch).await?;
            require_live_lease(&mut tx, lease).await?;
            tx.commit().await?;
            return Ok(OperationRun {
                id,
                revision: row.revision,
                lease_epoch: lease.epoch,
                intent,
            });
        }
        super::operation_binding::record_start(&mut tx, id, lease.epoch).await?;
        let revision = sqlx::query_scalar!(
            r#"UPDATE checklist.operations SET state = 'running', revision = revision + 1,
                   started_at = clock_timestamp()
               WHERE id = $1 AND state = 'queued' RETURNING revision::bigint AS "revision!""#,
            row.id
        )
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(Error::Conflict)?;
        require_live_lease(&mut tx, lease).await?;
        tx.commit().await?;
        Ok(OperationRun {
            id,
            revision,
            lease_epoch: lease.epoch,
            intent,
        })
    }

    /// Publish one worker result. Recheck both the lease and the captured
    /// removal epoch before the callback can write any domain state.
    pub async fn finish_operation<F>(
        &self,
        caller: Caller<'_>,
        scope: Scope<'_>,
        run: &OperationRun,
        lease: &Lease,
        policy: &impl Authorize,
        apply: F,
    ) -> Result<(), Error>
    where
        F: for<'db> AsyncFnOnce(&'db mut PgConnection) -> Result<TransactionWork<Terminal>, Error>,
    {
        let (mut tx, command, row) = self.lock_running_operation(caller, scope, run, lease, policy).await?;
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


    pub(crate) async fn stage_running_operation<T>(
        &self,
        caller: Caller<'_>,
        scope: Scope<'_>,
        run: &OperationRun,
        lease: &Lease,
        policy: &impl Authorize,
        stage: impl for<'db> AsyncFnOnce(&'db mut PgConnection) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let (mut tx, _, _) = self.lock_running_operation(caller, scope, run, lease, policy).await?;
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
    ) -> Result<(sqlx::Transaction<'static, sqlx::Postgres>, CommandRow, OperationRow), Error> {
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
    pub async fn restart_operations(&self) -> Result<(), Error> {
        let mut tx = begin_exclusive(&self.pool).await?;
        check_identity(&mut tx, self.identity, Some(Lane::Write)).await?;
        reconcile_operations(&mut tx, "OPERATION_INTERRUPTED").await?;
        tx.commit().await?;
        Ok(())
    }

    /// Reconcile only the runtime lanes whose previous writer has stopped.
    pub async fn restart_http_operations(&self) -> Result<(), Error> {
        let mut tx = begin_exclusive(&self.pool).await?;
        check_identity(&mut tx, self.identity, Some(Lane::Write)).await?;
        reconcile_selected(&mut tx, "OPERATION_INTERRUPTED", &[
            "backup_create", "backup_export", "backup_prune", "backup_prune_preview",
            "backup_incomplete_preview", "backup_incomplete_retire", "restore_create", "restore_preview",
            "media_round_delete", "review_evidence_add", "batch_review_record", "t3_thread_start",
        ]).await?;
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

async fn set_succeeded(db: &mut PgConnection, id: Uuid) -> Result<(), Error> {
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

async fn save_failure(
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
    .execute(&mut *db)
    .await?;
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

async fn retire_publication(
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

pub(crate) async fn restore_operations(db: &mut PgConnection) -> Result<(), Error> {
    reconcile_operations(db, "OPERATION_RESTORED").await?;
    sqlx::query!(
        "UPDATE checklist.operations SET recoverable = false, revision = revision + 1
         WHERE recoverable"
    )
    .execute(db)
    .await?;
    Ok(())
}

async fn repair_semantic_commits(db: &mut PgConnection, id: Option<Uuid>) -> Result<u64, Error> {
    let repaired = sqlx::query!(
        "UPDATE checklist.operations o SET state = 'succeeded', revision = o.revision + 1,
             outcome_unknown = false, recoverable = false, interruption_code = NULL,
             interruption_replay_until = NULL, terminal_at = COALESCE(o.terminal_at, clock_timestamp())
         FROM checklist.operation_semantic_commits proof
         WHERE o.id = proof.operation_id AND ($1::uuid IS NULL OR o.id = $1)
           AND (o.state IN ('queued','running') OR (o.state = 'failed' AND (o.recoverable OR o.method = 'backup_create')))",
        id
    )
    .execute(db)
    .await?;
    Ok(repaired.rows_affected())
}

async fn reconcile_operations(db: &mut PgConnection, code: &str) -> Result<(), Error> {
    reconcile_selected(db, code, &[]).await
}

async fn reconcile_selected(db: &mut PgConnection, code: &str, excluded: &[&str]) -> Result<(), Error> {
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
    .bind(code).bind(excluded)
    .execute(&mut *db)
    .await?;
    sqlx::query(
        "UPDATE checklist.worker_jobs j SET state = 'suspended', lease_owner = NULL,
             lease_until = NULL, last_error_code = $1
         FROM checklist.operations o WHERE j.kind = 'operation' AND j.target_id = o.id::text
           AND j.state IN ('ready','leased') AND o.state IN ('failed','succeeded')
           AND NOT (o.method=ANY($2::text[]))",
    )
    .bind(code).bind(excluded)
    .execute(db)
    .await?;
    Ok(())
}
