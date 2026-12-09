use super::*;
use sqlx::{Postgres, Transaction};

struct Submission<'c, 'w, 's> {
    command: &'c Command<'w>,
    scope: CommandScope<'s>,
    id: CommandId,
    canonical: String,
    epoch: i64,
    writable: bool,
    designated: bool,
}

type Applied = (ReceiptOutcome, Vec<crate::events::EventDraft>, bool);

impl AdmissionStore {
    pub(super) async fn submit_once<F>(
        &self,
        command: &Command<'_>,
        scope: CommandScope<'_>,
        id: CommandId,
        policy: &impl Authorize,
        apply: &mut F,
    ) -> Result<Receipt, Error>
    where
        F: for<'db> AsyncFnMut(
            &'db mut PgConnection,
        ) -> Result<TransactionWork<CommandOutcome>, Error>,
    {
        let (mut tx, installation) = self.begin(Lane::Read).await?;
        let project = scope.project();
        let epoch = lock_publication(
            &mut tx,
            command.removal_scope,
            project,
            command.removes_content && installation.writable,
        )
        .await?;
        let input = Submission {
            command,
            scope,
            id,
            canonical: id.to_string(),
            epoch,
            writable: installation.writable,
            designated: scope.designated_method().is_some(),
        };
        self.prepare_submission(&mut tx, &input, policy).await?;
        let access =
            authorize_submission(&mut tx, installation.authority_epoch, command, policy).await?;
        if is_legacy(&mut tx, id).await? {
            return replay_legacy(tx, &input, access).await;
        }
        let existing = self.admit_command(&mut tx, &input, policy).await?;
        scope
            .check_designation(&mut tx, command.caller, access)
            .await?;
        if let Some(existing) = existing {
            return self.replay_command(tx, &input, existing).await;
        }
        let (outcome, events, wake_jobs) = self.apply_submission(&mut tx, &input, apply).await?;
        finish_transaction(tx, events, wake_jobs).await?;
        Ok(Receipt {
            command_id: input.canonical,
            outcome,
        })
    }

    async fn prepare_submission(
        &self,
        db: &mut PgConnection,
        input: &Submission<'_, '_, '_>,
        policy: &impl Authorize,
    ) -> Result<(), Error> {
        let command = input.command;
        let scope = input.scope;
        let principal = command.caller.principal();
        let canonical = &input.canonical;
        let project = scope.project();
        if (policy.prepares_new() || input.designated)
            && input.writable
            && self
                .admission_key
                .verify(self.identity, principal, input.id, command.proof)
                .is_ok()
            && !recorded_command_exists(db, principal, canonical).await?
        {
            if input.designated {
                checklist_store_core::lock_project_work(db, project.ok_or(Error::InvalidInput)?)
                    .await?;
            }
            policy.prepare_new(db).await?;
        }
        Ok(())
    }
    async fn admit_command(
        &self,
        db: &mut PgConnection,
        input: &Submission<'_, '_, '_>,
        policy: &impl Authorize,
    ) -> Result<Option<CommandRow>, Error> {
        let command = input.command;
        let principal = command.caller.principal();
        let canonical = &input.canonical;
        let mut existing = command_row(db, principal, canonical).await?;
        if existing.is_none() {
            if !input.writable {
                return Err(Error::Fenced);
            }
            let reserved = if command.proof.is_none() && policy.reserved_command_id(db).await? {
                Some(
                    self.admission_key
                        .mint_exact(self.identity, principal, input.id),
                )
            } else {
                None
            };
            let proof = command.proof.or(reserved.as_ref().map(Admission::proof));
            self.admission_key
                .verify(self.identity, principal, input.id, proof)?;
            let inserted = insert_command(db, self.identity, input).await?;
            if !inserted {
                existing = Some(
                    command_row(db, principal, canonical)
                        .await?
                        .ok_or(Error::Conflict)?,
                );
            }
        }
        Ok(existing)
    }
    async fn replay_command(
        &self,
        mut tx: Transaction<'static, Postgres>,
        input: &Submission<'_, '_, '_>,
        existing: CommandRow,
    ) -> Result<Receipt, Error> {
        let command = input.command;
        let scope = input.scope;
        let canonical = &input.canonical;
        let project = scope.project();
        if existing.digest.as_deref() != Some(command.digest.bytes())
            || existing.project_id.as_deref() != project
            || existing.method.as_deref() != Some(command.method)
        {
            return Err(Error::IdempotencyConflict);
        }
        async {
            if !input.designated
                && input.writable
                && let Some(restarted) = crate::operations::try_readmit(
                    &mut tx,
                    self,
                    command,
                    input.id,
                    &existing,
                    input.epoch,
                )
                .await?
            {
                finish_transaction(tx, Vec::new(), true).await?;
                return Ok(Receipt {
                    command_id: canonical.clone(),
                    outcome: ReceiptOutcome::Operation(restarted),
                });
            }
            let receipt = project_receipt(&mut tx, existing).await?;
            tx.commit().await?;
            Ok(receipt)
        }
        .await
        .map_err(|error| committed_receipt_error(command.caller, canonical, error))
    }
    async fn apply_submission<F>(
        &self,
        tx: &mut Transaction<'static, Postgres>,
        input: &Submission<'_, '_, '_>,
        apply: &mut F,
    ) -> Result<Applied, Error>
    where
        F: for<'db> AsyncFnMut(
            &'db mut PgConnection,
        ) -> Result<TransactionWork<CommandOutcome>, Error>,
    {
        let command = input.command;
        let principal = command.caller.principal();
        let canonical = &input.canonical;
        let mut attempt = tx.begin().await?;
        let work = apply(&mut attempt).await?;
        Ok(match work.outcome {
            CommandOutcome::Complete(terminal @ Terminal::Failure { .. }) => {
                attempt.rollback().await?;
                save_terminal(tx, principal, canonical, &terminal, 0).await?;
                (ReceiptOutcome::Terminal(terminal), Vec::new(), false)
            }
            CommandOutcome::RejectAfterMaintenance { code, body } => {
                attempt.commit().await?;
                let terminal = Terminal::Failure { code, body };
                save_terminal(tx, principal, canonical, &terminal, 0).await?;
                mark_semantic(tx).await?;
                (ReceiptOutcome::Terminal(terminal), Vec::new(), false)
            }
            CommandOutcome::Complete(terminal @ Terminal::Success(_)) => {
                attempt.commit().await?;
                save_success(tx, input, &terminal, work.protected_refcount).await?;
                (
                    ReceiptOutcome::Terminal(terminal),
                    work.events,
                    work.wake_jobs,
                )
            }
            CommandOutcome::Queue { intent } => {
                if input.designated {
                    return Err(Error::Unauthorized);
                }
                // Queueing accepts only the intent. Writes made by the
                // domain preparation are discarded until worker execution.
                attempt.rollback().await?;
                let operation = crate::operations::enqueue(
                    tx,
                    command,
                    self.identity,
                    canonical,
                    input.epoch,
                    &intent,
                )
                .await?;
                (ReceiptOutcome::Operation(operation), Vec::new(), true)
            }
        })
    }
}

async fn replay_legacy(
    mut tx: Transaction<'static, Postgres>,
    input: &Submission<'_, '_, '_>,
    access: Access<'_>,
) -> Result<Receipt, Error> {
    let command = input.command;
    let scope = input.scope;
    let principal = command.caller.principal();
    let canonical = &input.canonical;
    let project = scope.project();
    let legacy = legacy_row(&mut tx, principal, canonical, project)
        .await?
        .ok_or(Error::AdmissionRequired)?;
    if legacy.method.as_deref() != Some(command.method)
        || legacy.legacy_digest.is_none()
        || legacy.legacy_digest.as_deref() != command.legacy_digest
    {
        return Err(Error::AdmissionRequired);
    }
    scope
        .check_designation(&mut tx, command.caller, access)
        .await?;
    let receipt = project_receipt(&mut tx, legacy).await?;
    tx.commit().await?;
    Ok(receipt)
}

async fn insert_command(
    db: &mut PgConnection,
    identity: crate::base::Identity,
    input: &Submission<'_, '_, '_>,
) -> Result<bool, Error> {
    let command = input.command;
    let scope = input.scope;
    let principal = command.caller.principal();
    let canonical = &input.canonical;
    let project = scope.project();
    let inserted = sqlx::query!(
        "INSERT INTO checklist.commands
                    (principal,command_id,project_id,method,digest,incarnation,admitted_at,state)
                 VALUES ($1,$2,$3,$4,$5,$6,clock_timestamp(),'accepted')
                 ON CONFLICT (principal,command_id) DO NOTHING",
        principal,
        canonical,
        project,
        command.method,
        command.digest.bytes(),
        identity.incarnation
    )
    .execute(&mut *db)
    .await?;
    Ok(inserted.rows_affected() != 0)
}

async fn save_success(
    db: &mut PgConnection,
    input: &Submission<'_, '_, '_>,
    terminal: &Terminal,
    protected_refcount: i32,
) -> Result<(), Error> {
    save_terminal(
        db,
        input.command.caller.principal(),
        &input.canonical,
        terminal,
        protected_refcount,
    )
    .await?;
    mark_semantic(db).await
}
