mod finish;

use super::*;
use finish::{insert_command, lock_publication_boxed, replay_legacy};
use sqlx::{Postgres, Transaction};
use std::future::Future;
use std::pin::Pin;

type BoxFut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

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
        let epoch = lock_publication_boxed(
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
        self.apply_submission(tx, &input, apply).await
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
            self.verify_command(command, input.id, proof)?;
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
    fn replay_command<'a>(
        &'a self,
        tx: Transaction<'static, Postgres>,
        input: &'a Submission<'a, 'a, 'a>,
        existing: CommandRow,
    ) -> BoxFut<'a, Result<Receipt, Error>> {
        Box::pin(self.replay_command_inner(tx, input, existing))
    }

    async fn replay_command_inner(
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
        mut tx: Transaction<'static, Postgres>,
        input: &Submission<'_, '_, '_>,
        apply: &mut F,
    ) -> Result<Receipt, Error>
    where
        F: for<'db> AsyncFnMut(
            &'db mut PgConnection,
        ) -> Result<TransactionWork<CommandOutcome>, Error>,
    {
        let mut attempt = tx.begin().await?;
        let work = apply(&mut attempt).await?;
        match &work.outcome {
            CommandOutcome::Complete(Terminal::Failure { .. }) | CommandOutcome::Queue { .. } => {
                attempt.rollback().await?;
            }
            CommandOutcome::RejectAfterMaintenance { .. }
            | CommandOutcome::Complete(Terminal::Success(_)) => {
                attempt.commit().await?;
            }
        }
        self.complete_submission(tx, input, work).await
    }
}
