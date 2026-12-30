mod bound;
mod journal;
mod lookup;
mod submit;

pub use bound::{
    BoundReceiptError, BoundReceiptQuery, BoundReceiptRead, expected_operation,
    hydrate_message_payload, hydrate_receipt_payload, is_pending_operation, locate_bound_address,
    map_hydration_error, receipt_body_mut, recoverable_owner_command, terminal_message_payload,
    verify_operation_locator, wrap_owned_status_error,
};
pub use lookup::{
    AddressLocator, CommandAddress, StatusLookup, find_command_address, lock_project_removal,
    lock_store_removal, owner_owns_command, read_status_in_tx, status_commit_error,
};
use lookup::{committed_receipt_error, lock_status_removal};

pub(crate) use journal::{
    command_row, lock_publication, lock_removal, project_receipt, save_terminal,
};
use journal::{legacy_row, probe_command_state, probe_legacy_and_command_row};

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
        // The schema contract allows at most one retry of a transient
        // serialization, deadlock or lock-timeout failure.
        let result = self
            .submit_once(command, scope, id, policy, &mut apply)
            .await;
        if !result.as_ref().is_err_and(is_retryable_submit_error) {
            return result;
        }
        let jitter = 20 + u64::from(Uuid::new_v4().as_bytes()[0] % 45);
        tokio::time::sleep(Duration::from_millis(jitter)).await;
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
        let lookup = StatusLookup {
            authority_epoch: installation.authority_epoch,
            caller,
            scope,
            id,
        };
        let (receipt, legacy) = read_status_in_tx(&mut tx, lookup, policy).await?;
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
        let retired = sqlx::query(
            "WITH due_ok AS (
                SELECT ctid, replay_until, principal, command_id FROM checklist.commands
                WHERE protected_refcount = 0 AND state = 'succeeded'
                  AND replay_until IS NOT NULL AND replay_until >= $2::timestamptz
                  AND replay_until <= statement_timestamp()
                ORDER BY replay_until, principal, command_id LIMIT $1 FOR UPDATE SKIP LOCKED
             ), due_err AS (
                SELECT ctid, replay_until, principal, command_id FROM checklist.commands
                WHERE protected_refcount = 0 AND state = 'failed'
                  AND replay_until IS NOT NULL AND replay_until >= $2::timestamptz
                  AND replay_until <= statement_timestamp()
                ORDER BY replay_until, principal, command_id LIMIT $1 FOR UPDATE SKIP LOCKED
             ), picked AS (
                SELECT ctid FROM (
                    SELECT ctid, replay_until, principal, command_id FROM due_ok
                    UNION ALL
                    SELECT ctid, replay_until, principal, command_id FROM due_err
                ) due
                ORDER BY replay_until, principal, command_id LIMIT $1
             )
             UPDATE checklist.commands c SET state = 'expired', result = NULL, payload_id = NULL
             FROM picked WHERE c.ctid = picked.ctid",
        )
        .bind(i64::from(limit))
        .bind("-infinity")
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(retired.rows_affected())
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

fn is_retryable_submit_error(error: &Error) -> bool {
    matches!(error, Error::Database(_) | Error::ReceiptUnavailable { .. })
        && error.is_lock_contention()
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::error::{DatabaseError, ErrorKind};
    use std::{borrow::Cow, error::Error as StdError, fmt};

    #[derive(Debug)]
    struct TransientSqlState(&'static str);

    impl fmt::Display for TransientSqlState {
        fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(out, "sqlstate {}", self.0)
        }
    }

    impl StdError for TransientSqlState {}

    impl DatabaseError for TransientSqlState {
        fn kind(&self) -> ErrorKind {
            ErrorKind::Other
        }
        fn message(&self) -> &str {
            "transient contention"
        }
        fn code(&self) -> Option<Cow<'_, str>> {
            Some(Cow::Borrowed(self.0))
        }
        fn into_error(self: Box<Self>) -> Box<dyn StdError + Send + Sync + 'static> {
            self
        }
        fn as_error(&self) -> &(dyn StdError + Send + Sync + 'static) {
            self
        }
        fn as_error_mut(&mut self) -> &mut (dyn StdError + Send + Sync + 'static) {
            self
        }
    }

    #[test]
    fn transient_sqlstates_retry_across_receipt_unavailable() {
        let make =
            |sqlstate| Error::from(sqlx::Error::Database(Box::new(TransientSqlState(sqlstate))));
        for sqlstate in ["40001", "40P01", "55P03"] {
            assert!(is_retryable_submit_error(&make(sqlstate)));
            assert!(is_retryable_submit_error(&Error::receipt_unavailable(
                "cmd-owner",
                make(sqlstate),
            )));
        }
        assert!(!is_retryable_submit_error(&make("23505")));
        assert!(!is_retryable_submit_error(&Error::receipt_unavailable(
            "cmd-owner",
            make("23505"),
        )));
        assert!(!is_retryable_submit_error(&Error::receipt_unavailable(
            "cmd-owner",
            Error::Conflict,
        )));
    }
}
