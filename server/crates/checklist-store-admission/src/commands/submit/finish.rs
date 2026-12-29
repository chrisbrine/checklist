use super::super::{legacy_row, mark_semantic};
use super::{Applied, BoxFut, Submission, save_terminal};
use crate::AdmissionStore;
use crate::base::Error;
use crate::commands::{Access, Receipt, ReceiptOutcome, lock_publication, project_receipt};
use crate::events::finish_transaction;
use crate::{CommandOutcome, RemovalScope, Terminal, TransactionWork};
use sqlx::{PgConnection, Postgres, Transaction};

impl AdmissionStore {
    pub(super) fn complete_submission<'a>(
        &'a self,
        tx: Transaction<'static, Postgres>,
        input: &'a Submission<'a, 'a, 'a>,
        work: TransactionWork<CommandOutcome>,
    ) -> BoxFut<'a, Result<Receipt, Error>> {
        Box::pin(self.complete_submission_inner(tx, input, work))
    }

    async fn complete_submission_inner(
        &self,
        mut tx: Transaction<'static, Postgres>,
        input: &Submission<'_, '_, '_>,
        work: TransactionWork<CommandOutcome>,
    ) -> Result<Receipt, Error> {
        let command = input.command;
        let principal = command.caller.principal();
        let canonical = &input.canonical;
        let (outcome, events, wake_jobs): Applied = match work.outcome {
            CommandOutcome::Complete(terminal @ Terminal::Failure { .. }) => {
                save_terminal(&mut tx, principal, canonical, &terminal, 0).await?;
                (ReceiptOutcome::Terminal(terminal), Vec::new(), false)
            }
            CommandOutcome::RejectAfterMaintenance { code, body } => {
                let terminal = Terminal::Failure { code, body };
                save_terminal(&mut tx, principal, canonical, &terminal, 0).await?;
                mark_semantic(&mut tx).await?;
                (ReceiptOutcome::Terminal(terminal), Vec::new(), false)
            }
            CommandOutcome::Complete(terminal @ Terminal::Success(_)) => {
                save_success(&mut tx, input, &terminal, work.protected_refcount).await?;
                (
                    ReceiptOutcome::Terminal(terminal),
                    work.events,
                    work.wake_jobs,
                )
            }
            CommandOutcome::Queue { intent } => {
                self.enqueue_submission(&mut tx, input, &intent).await?
            }
        };
        finish_transaction(tx, events, wake_jobs).await?;
        Ok(Receipt {
            command_id: input.canonical.clone(),
            outcome,
        })
    }

    async fn enqueue_submission(
        &self,
        tx: &mut Transaction<'static, Postgres>,
        input: &Submission<'_, '_, '_>,
        intent: &crate::ReceiptBody,
    ) -> Result<Applied, Error> {
        if input.designated {
            return Err(Error::Unauthorized);
        }
        let operation = crate::operations::enqueue(
            tx,
            input.command,
            self.identity,
            &input.canonical,
            input.epoch,
            intent,
        )
        .await?;
        Ok((ReceiptOutcome::Operation(operation), Vec::new(), true))
    }
}

pub(super) fn lock_publication_boxed<'a>(
    db: &'a mut PgConnection,
    scope: RemovalScope,
    project: Option<&'a str>,
    exclusive: bool,
) -> BoxFut<'a, Result<i64, Error>> {
    Box::pin(lock_publication(db, scope, project, exclusive))
}

pub(super) fn replay_legacy<'a>(
    tx: Transaction<'static, Postgres>,
    input: &'a Submission<'a, 'a, 'a>,
    access: Access<'a>,
) -> BoxFut<'a, Result<Receipt, Error>> {
    Box::pin(replay_legacy_inner(tx, input, access))
}

async fn replay_legacy_inner(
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

pub(super) fn insert_fresh_command<'a>(
    db: &'a mut PgConnection,
    identity: crate::base::Identity,
    input: &'a Submission<'a, 'a, 'a>,
) -> BoxFut<'a, Result<(bool, bool), Error>> {
    Box::pin(insert_fresh_command_inner(db, identity, input))
}

async fn insert_fresh_command_inner(
    db: &mut PgConnection,
    identity: crate::base::Identity,
    input: &Submission<'_, '_, '_>,
) -> Result<(bool, bool), Error> {
    let command = input.command;
    let scope = input.scope;
    let principal = command.caller.principal();
    let canonical = &input.canonical;
    let project = scope.project();
    Ok(sqlx::query_as::<_, (bool, bool)>(
        "WITH legacy AS (
             SELECT EXISTS (SELECT FROM checklist.legacy_command_ids WHERE command_id = $7) AS reserved
         ), inserted AS (
             INSERT INTO checklist.commands
                 (principal,command_id,project_id,method,digest,incarnation,admitted_at,state)
             SELECT $1,$2,$3,$4,$5,$6,clock_timestamp(),'accepted'
             FROM legacy
             WHERE NOT legacy.reserved
             ON CONFLICT (principal,command_id) DO NOTHING
             RETURNING 1
         )
         SELECT legacy.reserved, EXISTS (SELECT FROM inserted)
         FROM legacy",
    )
    .bind(principal)
    .bind(canonical)
    .bind(project)
    .bind(command.method)
    .bind(command.digest.bytes())
    .bind(identity.incarnation)
    .bind(input.id.as_uuid())
    .fetch_one(&mut *db)
    .await?)
}

pub(super) fn insert_command<'a>(
    db: &'a mut PgConnection,
    identity: crate::base::Identity,
    input: &'a Submission<'a, 'a, 'a>,
) -> BoxFut<'a, Result<bool, Error>> {
    Box::pin(insert_command_inner(db, identity, input))
}

async fn insert_command_inner(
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
