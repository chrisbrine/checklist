mod journal;
mod submit;

pub(crate) use journal::{
    command_row, lock_publication, lock_removal, project_receipt, save_terminal,
};
use journal::{is_legacy, legacy_row, legacy_status, recorded_command_exists};

use super::{
    Access, Admission, Authorize, Caller, CommandDigest, CommandId, CommandScope, IssuerKind,
    Scope, check_caller,
};
use crate::AdmissionStore;
use crate::base::{Error, Lane, mark_semantic};
use crate::events::finish_transaction;
use crate::{CommandOutcome, ReceiptBody, RemovalScope, Terminal, TransactionWork};
use serde_json::Value;
use sqlx::{Acquire, PgConnection};
use std::time::Duration;
use uuid::Uuid;

pub struct Command<'a> {
    pub caller: Caller<'a>,
    /// For a designated command this authorizes the worker in its home project.
    pub scope: Scope<'a>,
    pub method: &'a str,
    pub wire_id: &'a str,
    pub proof: Option<&'a str>,
    pub digest: CommandDigest,
    /// Verified by the method's Swift-compatible canonicalizer, if available.
    pub legacy_digest: Option<&'a str>,
    pub removal_scope: RemovalScope,
    /// Acquire the removal fence exclusively before touching a removal target.
    pub removes_content: bool,
}

#[derive(Debug, PartialEq)]
pub struct Receipt {
    pub command_id: String,
    pub outcome: ReceiptOutcome,
}

#[derive(Debug, PartialEq)]
pub enum ReceiptOutcome {
    Terminal(Terminal),
    Operation(super::Operation),
    HistoricalStatus { state: String },
}

pub(super) struct CommandRow {
    pub principal: String,
    pub command_id: String,
    pub project_id: Option<String>,
    pub method: Option<String>,
    pub digest: Option<Vec<u8>>,
    pub legacy_digest: Option<String>,
    pub incarnation: Option<Uuid>,
    pub state: String,
    pub expired: bool,
    pub result: Option<Value>,
    pub payload_id: Option<Uuid>,
    pub outcome_code: Option<String>,
}

impl CommandRow {
    pub(super) fn method(&self) -> Result<&str, Error> {
        self.method.as_deref().ok_or(Error::NotFound)
    }

    pub(super) fn projection(&self) -> Result<Terminal, Error> {
        if self.expired {
            return Err(Error::ResultExpired);
        }
        let body = match (&self.result, self.payload_id) {
            (Some(value), None) => Some(ReceiptBody::Inline(value.clone())),
            (None, Some(id)) => Some(ReceiptBody::Payload(id)),
            (None, None) => None,
            (Some(_), Some(_)) => return Err(Error::Conflict),
        };
        match self.state.as_str() {
            "succeeded" => Ok(Terminal::Success(body.ok_or(Error::Conflict)?)),
            "failed" => Ok(Terminal::Failure {
                code: self.outcome_code.clone().ok_or(Error::Conflict)?,
                body,
            }),
            _ => Err(Error::Conflict),
        }
    }
}

impl AdmissionStore {
    pub async fn mint_command(
        &self,
        caller: Caller<'_>,
        policy: &impl Authorize,
    ) -> Result<Admission, Error> {
        let (mut tx, installation) = self.begin(Lane::Write).await?;
        check_caller(
            &mut tx,
            installation.authority_epoch,
            caller,
            Scope::Installation,
        )
        .await?;
        policy
            .authorize(&mut tx, caller, Scope::Installation, Access::Mint)
            .await?;
        let admission = self.admission_key.mint(self.identity, caller.principal());
        tx.commit().await?;
        Ok(admission)
    }

    /// Apply a command once, or recover its current authorized receipt. The
    /// callback may be invoked a second time after an aborted SQL transaction.
    pub async fn submit<F>(
        &self,
        command: &Command<'_>,
        policy: &impl Authorize,
        apply: F,
    ) -> Result<Receipt, Error>
    where
        F: for<'db> AsyncFnMut(
            &'db mut PgConnection,
        ) -> Result<TransactionWork<CommandOutcome>, Error>,
    {
        self.submit_in_scope(
            command,
            CommandScope::Ordinary(command.scope),
            policy,
            apply,
        )
        .await
    }

    pub async fn submit_in_scope<F>(
        &self,
        command: &Command<'_>,
        scope: CommandScope<'_>,
        policy: &impl Authorize,
        mut apply: F,
    ) -> Result<Receipt, Error>
    where
        F: for<'db> AsyncFnMut(
            &'db mut PgConnection,
        ) -> Result<TransactionWork<CommandOutcome>, Error>,
    {
        let id: CommandId = command.wire_id.parse()?;
        if command.method.is_empty()
            || command.method.len() > 256
            || command.scope != scope.grant_scope()
        {
            return Err(Error::InvalidInput);
        }
        for attempt in 0..2u64 {
            let result = self
                .submit_once(command, scope, id, policy, &mut apply)
                .await;
            let retryable = matches!(
                &result,
                Err(error @ Error::Database(_))
                    if matches!(error.sqlstate(), Some("40001" | "40P01" | "55P03"))
            );
            if !retryable {
                return result;
            }
            let base = 20 * (attempt + 1);
            let jitter = base + u64::from(Uuid::new_v4().as_bytes()[0] % 45);
            tokio::time::sleep(Duration::from_millis(jitter)).await;
        }
        self.submit_once(command, scope, id, policy, &mut apply)
            .await
    }

    pub async fn command_status(
        &self,
        caller: Caller<'_>,
        scope: Scope<'_>,
        raw_id: &str,
        policy: &impl Authorize,
    ) -> Result<Receipt, Error> {
        self.command_status_in_scope(caller, CommandScope::Ordinary(scope), raw_id, policy)
            .await
    }

    pub async fn command_status_in_scope(
        &self,
        caller: Caller<'_>,
        scope: CommandScope<'_>,
        raw_id: &str,
        policy: &impl Authorize,
    ) -> Result<Receipt, Error> {
        let id: CommandId = raw_id.parse()?;
        let canonical = id.to_string();
        let (mut tx, installation) = self.begin(Lane::Read).await?;
        let project = scope.project();
        // Lookup must also serialize with store-wide removal of a scoped
        // receipt. The writer's project fence is acquired second.
        lock_status_removal(&mut tx, project).await?;
        let grant_scope = scope.grant_scope();
        check_caller(&mut tx, installation.authority_epoch, caller, grant_scope).await?;
        if let Some(method) = scope.designated_method() {
            let access = Access::Receipt { method };
            policy
                .authorize(&mut tx, caller, grant_scope, access)
                .await?;
        }
        let legacy = is_legacy(&mut tx, id).await?;
        let row = if legacy {
            legacy_row(&mut tx, caller.principal(), &canonical, project).await?
        } else {
            command_row(&mut tx, caller.principal(), &canonical).await?
        }
        .filter(|row| row.project_id.as_deref() == project)
        .ok_or(Error::NotFound)?;
        let method = row.method()?;
        authorize_status_method(&mut tx, caller, scope, policy, method).await?;
        let receipt = if legacy {
            legacy_status(row)?
        } else {
            project_receipt(&mut tx, row)
                .await
                .map_err(|error| committed_receipt_error(caller, &canonical, error))?
        };
        tx.commit()
            .await
            .map_err(Error::from)
            .map_err(|error| status_commit_error(legacy, caller, &canonical, error))?;
        Ok(receipt)
    }

    /// Retire a bounded batch of unprotected bodies while reserving original
    /// IDs, digests and semantic commit evidence for the lifetime of the store.
    pub async fn expire_receipts(&self, limit: u16) -> Result<u64, Error> {
        if !(1..=200).contains(&limit) {
            return Err(Error::InvalidInput);
        }
        let (mut tx, _) = self.begin(Lane::Write).await?;
        let retired = sqlx::query!(
            "WITH due AS (
                SELECT principal,command_id FROM checklist.commands
                WHERE state IN ('succeeded','failed') AND protected_refcount = 0
                  AND replay_until <= statement_timestamp()
                ORDER BY replay_until,principal,command_id LIMIT $1 FOR UPDATE SKIP LOCKED
             )
             UPDATE checklist.commands c SET state = 'expired', result = NULL, payload_id = NULL
             FROM due WHERE (c.principal,c.command_id) = (due.principal,due.command_id)",
            i64::from(limit)
        )
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(retired.rows_affected())
    }
}

fn committed_receipt_error(caller: Caller<'_>, id: &str, error: Error) -> Error {
    if !matches!(error, Error::ResultExpired)
        && matches!(
            caller,
            Caller::Issuer {
                kind: IssuerKind::OwnerDevice,
                ..
            }
        )
    {
        Error::receipt_unavailable(id, error)
    } else {
        error
    }
}

fn status_commit_error(legacy: bool, caller: Caller<'_>, id: &str, error: Error) -> Error {
    if legacy {
        error
    } else {
        committed_receipt_error(caller, id, error)
    }
}

async fn authorize_submission<'a>(
    db: &mut PgConnection,
    authority_epoch: i64,
    command: &Command<'a>,
    policy: &impl Authorize,
) -> Result<Access<'a>, Error> {
    check_caller(db, authority_epoch, command.caller, command.scope).await?;
    let access = Access::Command {
        method: command.method,
    };
    policy
        .authorize(db, command.caller, command.scope, access)
        .await?;
    Ok(access)
}

async fn authorize_status_method(
    db: &mut PgConnection,
    caller: Caller<'_>,
    scope: CommandScope<'_>,
    policy: &impl Authorize,
    method: &str,
) -> Result<(), Error> {
    match scope.designated_method() {
        Some(bound) if bound != method => return Err(Error::NotFound),
        Some(_) => {
            scope
                .check_designation(db, caller, Access::Receipt { method })
                .await?
        }
        None => {
            policy
                .authorize(db, caller, scope.grant_scope(), Access::Receipt { method })
                .await?
        }
    }
    Ok(())
}

async fn lock_status_removal(db: &mut PgConnection, project: Option<&str>) -> Result<(), Error> {
    lock_removal(db, RemovalScope::Store, None, false).await?;
    if project.is_some() {
        lock_removal(db, RemovalScope::Project, project, false).await?;
    }
    Ok(())
}
