mod finish;

use super::*;
use finish::{insert_command, insert_fresh_command, lock_publication_boxed, replay_legacy};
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

#[derive(Clone, Copy, Eq, PartialEq)]
enum CommandProbe {
    Absent,
    Recorded,
    Legacy,
}

enum AdmitOutcome {
    Legacy,
    Admitted(Option<Box<CommandRow>>),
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
        let probed = self.prepare_submission(&mut tx, &input, policy).await?;
        let access =
            authorize_submission(&mut tx, installation.authority_epoch, command, policy).await?;
        let existing = match self.admit_command(&mut tx, &input, policy, probed).await? {
            AdmitOutcome::Legacy => return replay_legacy(tx, &input, access).await,
            AdmitOutcome::Admitted(existing) => existing,
        };
        scope
            .check_designation(&mut tx, command.caller, access)
            .await?;
        if let Some(existing) = existing {
            return self.replay_command(tx, &input, *existing).await;
        }
        self.apply_submission(tx, &input, apply).await
    }

    async fn prepare_submission(
        &self,
        db: &mut PgConnection,
        input: &Submission<'_, '_, '_>,
        policy: &impl Authorize,
    ) -> Result<Option<CommandProbe>, Error> {
        let command = input.command;
        let principal = command.caller.principal();
        if !(policy.prepares_new() || input.designated)
            || !input.writable
            || self
                .verify_command(command, input.id, command.proof)
                .is_err()
        {
            return Ok(None);
        }
        let (exists, legacy) =
            probe_command_state(db, principal, &input.canonical, input.id).await?;
        if legacy {
            return Ok(Some(CommandProbe::Legacy));
        }
        if exists {
            return Ok(Some(CommandProbe::Recorded));
        }
        if input.designated {
            let project = input.scope.project().ok_or(Error::InvalidInput)?;
            checklist_store_core::lock_project_work(db, project).await?;
        }
        policy.prepare_new(db).await?;
        Ok(Some(CommandProbe::Absent))
    }

    async fn admit_command(
        &self,
        db: &mut PgConnection,
        input: &Submission<'_, '_, '_>,
        policy: &impl Authorize,
        probed: Option<CommandProbe>,
    ) -> Result<AdmitOutcome, Error> {
        match probed {
            Some(CommandProbe::Legacy) => Ok(AdmitOutcome::Legacy),
            Some(CommandProbe::Absent) => self.admit_absent(db, input).await,
            Some(CommandProbe::Recorded) => self.admit_recorded(db, input, policy).await,
            None => self.admit_unprobed(db, input, policy).await,
        }
    }

    async fn admit_absent(
        &self,
        db: &mut PgConnection,
        input: &Submission<'_, '_, '_>,
    ) -> Result<AdmitOutcome, Error> {
        self.verify_command(input.command, input.id, input.command.proof)?;
        if insert_command(db, self.identity, input).await? {
            return Ok(AdmitOutcome::Admitted(None));
        }
        load_existing_admitted(db, input).await
    }

    async fn admit_recorded(
        &self,
        db: &mut PgConnection,
        input: &Submission<'_, '_, '_>,
        policy: &impl Authorize,
    ) -> Result<AdmitOutcome, Error> {
        let principal = input.command.caller.principal();
        if let Some(row) = command_row(db, principal, &input.canonical).await? {
            return Ok(AdmitOutcome::Admitted(Some(Box::new(row))));
        }
        self.admit_new_command(db, input, policy).await
    }

    async fn admit_unprobed(
        &self,
        db: &mut PgConnection,
        input: &Submission<'_, '_, '_>,
        policy: &impl Authorize,
    ) -> Result<AdmitOutcome, Error> {
        let command = input.command;
        if input.writable
            && self
                .verify_command(command, input.id, command.proof)
                .is_ok()
        {
            return self.admit_fresh_unprobed(db, input).await;
        }
        let principal = command.caller.principal();
        let (legacy, existing) =
            probe_legacy_and_command_row(db, principal, &input.canonical, input.id).await?;
        if legacy {
            return Ok(AdmitOutcome::Legacy);
        }
        if let Some(row) = existing {
            return Ok(AdmitOutcome::Admitted(Some(Box::new(row))));
        }
        self.admit_new_command(db, input, policy).await
    }

    async fn admit_fresh_unprobed(
        &self,
        db: &mut PgConnection,
        input: &Submission<'_, '_, '_>,
    ) -> Result<AdmitOutcome, Error> {
        let (legacy, inserted) = insert_fresh_command(db, self.identity, input).await?;
        if legacy {
            return Ok(AdmitOutcome::Legacy);
        }
        if inserted {
            return Ok(AdmitOutcome::Admitted(None));
        }
        load_existing_admitted(db, input).await
    }

    async fn admit_new_command(
        &self,
        db: &mut PgConnection,
        input: &Submission<'_, '_, '_>,
        policy: &impl Authorize,
    ) -> Result<AdmitOutcome, Error> {
        let command = input.command;
        let principal = command.caller.principal();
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
        if insert_command(db, self.identity, input).await? {
            return Ok(AdmitOutcome::Admitted(None));
        }
        load_existing_admitted(db, input).await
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
        tx: Transaction<'static, Postgres>,
        input: &Submission<'_, '_, '_>,
        existing: CommandRow,
    ) -> Result<Receipt, Error> {
        let command = input.command;
        let canonical = &input.canonical;
        if existing.digest.as_deref() != Some(command.digest.bytes())
            || existing.project_id.as_deref() != input.scope.project()
            || existing.method.as_deref() != Some(command.method)
        {
            return Err(Error::IdempotencyConflict);
        }
        self.finish_replay_command(tx, input, existing)
            .await
            .map_err(|error| committed_receipt_error(command.caller, canonical, error))
    }

    async fn finish_replay_command(
        &self,
        mut tx: Transaction<'static, Postgres>,
        input: &Submission<'_, '_, '_>,
        existing: CommandRow,
    ) -> Result<Receipt, Error> {
        if !input.designated
            && input.writable
            && let Some(restarted) = crate::operations::try_readmit(
                &mut tx,
                self,
                input.command,
                input.id,
                &existing,
                input.epoch,
            )
            .await?
        {
            finish_transaction(tx, Vec::new(), true).await?;
            return Ok(Receipt {
                command_id: input.canonical.clone(),
                outcome: ReceiptOutcome::Operation(restarted),
            });
        }
        let receipt = project_receipt(&mut tx, existing).await?;
        tx.commit().await?;
        Ok(receipt)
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

async fn load_existing_admitted(
    db: &mut PgConnection,
    input: &Submission<'_, '_, '_>,
) -> Result<AdmitOutcome, Error> {
    let row = command_row(db, input.command.caller.principal(), &input.canonical)
        .await?
        .ok_or(Error::Conflict)?;
    Ok(AdmitOutcome::Admitted(Some(Box::new(row))))
}
