use super::{
    Access, Admission, Authorize, Caller, CommandDigest, CommandId, CommandScope, IssuerKind, Scope,
    check_caller,
};
use crate::base::{Error, Lane, Store, mark_semantic};
use crate::events::{EventDraft, finish_transaction};
use serde_json::Value;
use sqlx::{Acquire, PgConnection};
use std::time::Duration;
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RemovalScope {
    Store,
    Project,
}

impl RemovalScope {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Store => "store",
            Self::Project => "project",
        }
    }
}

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
pub enum ReceiptBody {
    Inline(Value),
    Payload(Uuid),
}

impl ReceiptBody {
    pub(crate) fn split(&self) -> (Option<&Value>, Option<Uuid>) {
        match self {
            Self::Inline(value) => (Some(value), None),
            Self::Payload(id) => (None, Some(*id)),
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum Terminal {
    Success(ReceiptBody),
    Failure {
        code: String,
        body: Option<ReceiptBody>,
    },
}

pub enum CommandOutcome {
    Complete(Terminal),
    Queue { intent: ReceiptBody },
}

/// A callback holds only database locks. Do external preparation before
/// calling the store, and admit external effects through the queue fence.
pub struct TransactionWork<T> {
    pub outcome: T,
    pub events: Vec<EventDraft>,
    pub wake_jobs: bool,
    pub protected_refcount: i32,
}

impl<T> TransactionWork<T> {
    pub fn new(outcome: T) -> Self {
        Self {
            outcome,
            events: Vec::new(),
            wake_jobs: false,
            protected_refcount: 0,
        }
    }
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
    pub fn method(&self) -> Result<&str, Error> {
        self.method.as_deref().ok_or(Error::NotFound)
    }

    pub fn projection(&self) -> Result<Terminal, Error> {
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

impl Store {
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

    pub(crate) async fn submit_in_scope<F>(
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
        let result = self
            .submit_once(command, scope, id, policy, &mut apply)
            .await;
        if let Err(error @ Error::Database(_)) = &result
            && matches!(error.sqlstate(), Some("40001" | "40P01"))
        {
            let jitter = 5 + u64::from(Uuid::new_v4().as_bytes()[0] % 21);
            tokio::time::sleep(Duration::from_millis(jitter)).await;
            return self
                .submit_once(command, scope, id, policy, &mut apply)
                .await;
        }
        result
    }

    async fn submit_once<F>(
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
        let principal = command.caller.principal();
        let canonical = id.to_string();
        let designated = scope.designated_method().is_some();
        if (policy.prepares_new() || designated) && installation.writable
            && self.admission_key.verify(self.identity, principal, id, command.proof).is_ok()
            && !sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS (SELECT FROM checklist.commands WHERE principal=$1 AND command_id=$2)"
            ).bind(principal).bind(&canonical).fetch_one(&mut *tx).await?
        {
            if designated {
                crate::projects::lock_project_work(&mut tx, project.ok_or(Error::InvalidInput)?)
                    .await?;
            }
            policy.prepare_new(&mut tx).await?;
        }
        check_caller(
            &mut tx,
            installation.authority_epoch,
            command.caller,
            command.scope,
        )
        .await?;
        let access = Access::Command {
            method: command.method,
        };
        policy
            .authorize(&mut tx, command.caller, command.scope, access)
            .await?;
        if is_legacy(&mut tx, id).await? {
            let legacy = legacy_row(&mut tx, principal, &canonical, project)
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
            return Ok(receipt);
        }

        let mut existing = command_row(&mut tx, principal, &canonical).await?;
        if existing.is_none() {
            if !installation.writable {
                return Err(Error::Fenced);
            }
            let reserved = if command.proof.is_none() && policy.reserved_command_id(&mut tx).await? {
                Some(self.admission_key.mint_exact(self.identity, principal, id))
            } else {
                None
            };
            let proof = command.proof.or(reserved.as_ref().map(Admission::proof));
            self.admission_key.verify(self.identity, principal, id, proof)?;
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
                self.identity.incarnation
            )
            .execute(&mut *tx)
            .await?;
            if inserted.rows_affected() == 0 {
                existing = Some(
                    command_row(&mut tx, principal, &canonical)
                        .await?
                        .ok_or(Error::Conflict)?,
                );
            }
        }
        scope
            .check_designation(&mut tx, command.caller, access)
            .await?;
        if let Some(existing) = existing {
            if existing.digest.as_deref() != Some(command.digest.bytes())
                || existing.project_id.as_deref() != project
                || existing.method.as_deref() != Some(command.method)
            {
                return Err(Error::IdempotencyConflict);
            }
            return async {
                if !designated
                    && installation.writable
                    && let Some(restarted) =
                        super::operations::try_readmit(&mut tx, self, command, id, &existing, epoch)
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
            .map_err(|error| committed_receipt_error(command.caller, &canonical, error));
        }

        let (outcome, events, wake_jobs) = {
            let mut attempt = tx.begin().await?;
            let work = apply(&mut attempt).await?;
            match work.outcome {
                CommandOutcome::Complete(terminal @ Terminal::Failure { .. }) => {
                    attempt.rollback().await?;
                    save_terminal(&mut tx, principal, &canonical, &terminal, 0).await?;
                    (ReceiptOutcome::Terminal(terminal), Vec::new(), false)
                }
                CommandOutcome::Complete(terminal @ Terminal::Success(_)) => {
                    attempt.commit().await?;
                    save_terminal(
                        &mut tx,
                        principal,
                        &canonical,
                        &terminal,
                        work.protected_refcount,
                    )
                    .await?;
                    mark_semantic(&mut tx).await?;
                    (
                        ReceiptOutcome::Terminal(terminal),
                        work.events,
                        work.wake_jobs,
                    )
                }
                CommandOutcome::Queue { intent } => {
                    if designated {
                        return Err(Error::Unauthorized);
                    }
                    // Queueing accepts only the intent. Writes made by the
                    // domain preparation are discarded until worker execution.
                    attempt.rollback().await?;
                    let operation = super::operations::enqueue(
                        &mut tx,
                        command,
                        self.identity,
                        &canonical,
                        epoch,
                        &intent,
                    )
                    .await?;
                    (ReceiptOutcome::Operation(operation), Vec::new(), true)
                }
            }
        };
        finish_transaction(tx, events, wake_jobs).await?;
        Ok(Receipt {
            command_id: canonical,
            outcome,
        })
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

    pub(crate) async fn command_status_in_scope(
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
        lock_removal(&mut tx, RemovalScope::Store, None, false).await?;
        if project.is_some() {
            lock_removal(&mut tx, RemovalScope::Project, project, false).await?;
        }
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
        match scope.designated_method() {
            Some(bound) if bound != method => return Err(Error::NotFound),
            Some(_) => {
                scope
                    .check_designation(&mut tx, caller, Access::Receipt { method })
                    .await?
            }
            None => {
                policy
                    .authorize(&mut tx, caller, grant_scope, Access::Receipt { method })
                    .await?
            }
        }
        let receipt = if legacy {
            if row.expired {
                return Err(Error::ResultExpired);
            }
            Receipt {
                command_id: row.command_id,
                outcome: ReceiptOutcome::HistoricalStatus { state: row.state },
            }
        } else {
            project_receipt(&mut tx, row)
                .await
                .map_err(|error| committed_receipt_error(caller, &canonical, error))?
        };
        tx.commit().await.map_err(Error::from).map_err(|error| {
            if legacy { error } else { committed_receipt_error(caller, &canonical, error) }
        })?;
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
        && matches!(caller, Caller::Issuer { kind: IssuerKind::OwnerDevice, .. })
    {
        Error::receipt_unavailable(id, error)
    } else {
        error
    }
}

pub(super) async fn command_row(
    db: &mut PgConnection,
    principal: &str,
    id: &str,
) -> Result<Option<CommandRow>, Error> {
    Ok(sqlx::query_as!(
        CommandRow,
        r#"SELECT principal::text AS "principal!", command_id::text AS "command_id!",
                  project_id::text AS "project_id?", method, digest::bytea AS "digest?",
                  legacy_digest, incarnation, state,
                  (state = 'expired' OR COALESCE(replay_until <= clock_timestamp()
                      AND protected_refcount = 0, false)) AS "expired!",
                  result::jsonb AS "result?", payload_id, outcome_code
           FROM checklist.commands
           WHERE principal = $1 AND command_id = $2 AND receipt_kind = 'command'
           FOR UPDATE"#,
        principal,
        id
    )
    .fetch_optional(db)
    .await?)
}

async fn is_legacy(db: &mut PgConnection, id: CommandId) -> Result<bool, Error> {
    Ok(sqlx::query_scalar!(
        r#"SELECT EXISTS (SELECT FROM checklist.legacy_command_ids WHERE command_id = $1) AS "reserved!""#,
        id.as_uuid()
    )
    .fetch_one(db)
    .await?)
}

async fn legacy_row(
    db: &mut PgConnection,
    principal: &str,
    canonical: &str,
    project: Option<&str>,
) -> Result<Option<CommandRow>, Error> {
    let mut rows = sqlx::query_as!(
        CommandRow,
        r#"SELECT c.principal::text AS "principal!", c.command_id::text AS "command_id!",
                  c.project_id::text AS "project_id?", c.method, c.digest::bytea AS "digest?",
                  c.legacy_digest, c.incarnation, c.state,
                  (c.state = 'expired' OR COALESCE(c.replay_until <= clock_timestamp()
                      AND c.protected_refcount = 0, false)) AS "expired!",
                  c.result::jsonb AS "result?", c.payload_id, c.outcome_code
           FROM checklist.legacy_principal_bindings b
           JOIN checklist.promotion_boundary p ON p.source_snapshot_id = b.source_snapshot_id
           JOIN checklist.commands c ON c.principal = b.legacy_principal
           WHERE b.verified_principal = $1 AND lower(c.command_id COLLATE "C") = $2
             AND c.project_id IS NOT DISTINCT FROM $3 AND c.receipt_kind = 'command'
             AND c.legacy_digest IS NOT NULL
           LIMIT 2 FOR UPDATE OF c"#,
        principal,
        canonical,
        project
    )
    .fetch_all(db)
    .await?;
    if rows.len() == 1 {
        Ok(rows.pop())
    } else {
        Ok(None)
    }
}

pub(super) async fn project_receipt(
    db: &mut PgConnection,
    row: CommandRow,
) -> Result<Receipt, Error> {
    let outcome =
        match super::operations::row_by_command(db, &row.principal, &row.command_id).await? {
            Some(op) => ReceiptOutcome::Operation(super::operations::project(db, op, &row).await?),
            None => ReceiptOutcome::Terminal(row.projection()?),
        };
    Ok(Receipt {
        command_id: row.command_id,
        outcome,
    })
}

pub(super) async fn save_terminal(
    db: &mut PgConnection,
    principal: &str,
    id: &str,
    terminal: &Terminal,
    protected: i32,
) -> Result<(), Error> {
    let (state, code, body) = match terminal {
        Terminal::Success(body) => ("succeeded", None, Some(body)),
        Terminal::Failure { code, body } => ("failed", Some(code.as_str()), body.as_ref()),
    };
    let (inline, payload) = body.map(ReceiptBody::split).unwrap_or_default();
    let changed = sqlx::query!(
        "WITH terminal AS (SELECT clock_timestamp() AS now)
         UPDATE checklist.commands
         SET state = $3, outcome_code = $4, result = $5, payload_id = $6,
             terminal_at = terminal.now, replay_until = terminal.now + interval '30 days',
             semantic_committed = ($3 = 'succeeded'), protected_refcount = $7
         FROM terminal
         WHERE principal = $1 AND command_id = $2 AND state = 'accepted'",
        principal,
        id,
        state,
        code,
        inline,
        payload,
        protected
    )
    .execute(db)
    .await?;
    if changed.rows_affected() != 1 {
        return Err(Error::Conflict);
    }
    Ok(())
}

pub(super) async fn lock_removal(
    db: &mut PgConnection,
    scope: RemovalScope,
    project: Option<&str>,
    exclusive: bool,
) -> Result<i64, Error> {
    let epoch = match (scope, exclusive) {
        (RemovalScope::Store, false) => {
            sqlx::query_scalar!("SELECT epoch FROM checklist.store_removal_fence FOR SHARE")
                .fetch_one(db)
                .await?
        }
        (RemovalScope::Store, true) => {
            sqlx::query_scalar!("SELECT epoch FROM checklist.store_removal_fence FOR UPDATE")
                .fetch_one(db)
                .await?
        }
        (RemovalScope::Project, false) => sqlx::query_scalar!(
            "SELECT epoch FROM checklist.project_removal_fences WHERE project_id = $1 FOR SHARE",
            project.ok_or(Error::InvalidInput)?
        )
        .fetch_optional(db)
        .await?
        .ok_or(Error::NotFound)?,
        (RemovalScope::Project, true) => sqlx::query_scalar!(
            "SELECT epoch FROM checklist.project_removal_fences WHERE project_id = $1 FOR UPDATE",
            project.ok_or(Error::InvalidInput)?
        )
        .fetch_optional(db)
        .await?
        .ok_or(Error::NotFound)?,
    };
    Ok(epoch)
}

/// A removal advances the store and affected project epochs. Acquire both in
/// that order before credentials, commands or content rows are locked.
pub(super) async fn lock_publication(
    db: &mut PgConnection,
    scope: RemovalScope,
    project: Option<&str>,
    removing: bool,
) -> Result<i64, Error> {
    if !removing {
        return lock_removal(db, scope, project, false).await;
    }
    let store_epoch = lock_removal(db, RemovalScope::Store, None, true).await?;
    let project_epoch = match project {
        Some(id) => Some(lock_removal(db, RemovalScope::Project, Some(id), true).await?),
        None => None,
    };
    match scope {
        RemovalScope::Store => Ok(store_epoch),
        RemovalScope::Project => project_epoch.ok_or(Error::InvalidInput),
    }
}
