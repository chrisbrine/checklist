mod policy;

use super::{AgentAction, ReadContext, ReceiptAddress, ReceiptLocator, audience, caller, receipts};
use checklist_domain::identity::Audience;
use checklist_store_admission::{
    CommandId, CommandScope, Receipt, ReceiptBody, ReceiptOutcome, Scope, StatusLookup, Terminal,
    lock_project_removal, lock_store_removal, owner_owns_command, read_live_message_payload,
    read_status_in_tx, status_commit_error,
};
use checklist_store_core::{AuthError, Error, Lane};
use checklist_store_identity::CredentialIdentity;
use policy::{InTxPolicy, read_agent_receipt};
use serde_json::value::RawValue;
use sqlx::{PgConnection, Postgres, Transaction};

#[derive(Clone, Copy)]
pub struct BoundReceiptQuery<'a> {
    pub access: &'a str,
    pub locator: ReceiptLocator,
    pub project_hint: Option<&'a str>,
}

pub struct BoundReceiptRead {
    pub address: ReceiptAddress,
    pub receipt: Receipt,
    pub raw_message: Option<Box<RawValue>>,
    pub waiting_reason: Option<&'static str>,
}

pub struct BoundReceiptError {
    pub address: Option<ReceiptAddress>,
    pub error: AuthError,
}

fn bare(error: impl Into<AuthError>) -> BoundReceiptError {
    BoundReceiptError {
        address: None,
        error: error.into(),
    }
}

impl ReadContext<'_> {
    /// Resolve, authorize, lock and hydrate one caller receipt inside a single
    /// authenticated transaction while preserving removal fences and recovery.
    pub async fn read_bound_receipt(
        &self,
        query: BoundReceiptQuery<'_>,
        actions_for: impl FnOnce(&str) -> Vec<AgentAction>,
        on_authorized: impl FnOnce(),
    ) -> Result<BoundReceiptRead, BoundReceiptError> {
        let (tx, subject, address) = self.begin_bound_receipt(query).await?;
        let result = self
            .finish_bound_receipt(tx, (query, &subject, &address), actions_for, on_authorized)
            .await;
        match result {
            Ok((receipt, raw_message, waiting_reason)) => Ok(BoundReceiptRead {
                address,
                receipt,
                raw_message,
                waiting_reason,
            }),
            Err(error) => Err(BoundReceiptError {
                address: Some(address),
                error,
            }),
        }
    }

    async fn begin_bound_receipt(
        &self,
        query: BoundReceiptQuery<'_>,
    ) -> Result<
        (
            Transaction<'static, Postgres>,
            CredentialIdentity,
            ReceiptAddress,
        ),
        BoundReceiptError,
    > {
        let audience = audience(query.access).map_err(bare)?;
        let (mut tx, state) = self.primary.begin(Lane::Read).await.map_err(bare)?;
        lock_store_removal(&mut tx).await.map_err(bare)?;
        let subject = self
            .credentials
            .check_access(&mut tx, query.access, audience, state.authority_epoch)
            .await
            .map_err(bare)?;
        let address = receipts::find_receipt_address(&mut tx, &subject.principal, query.locator)
            .await
            .map_err(bare)?;
        if query
            .project_hint
            .is_some_and(|hint| Some(hint) != address.project.as_deref())
        {
            return Err(bare(Error::NotFound));
        }
        Ok((tx, subject, address))
    }

    async fn finish_bound_receipt(
        &self,
        mut tx: Transaction<'static, Postgres>,
        (query, subject, address): (BoundReceiptQuery<'_>, &CredentialIdentity, &ReceiptAddress),
        actions_for: impl FnOnce(&str) -> Vec<AgentAction>,
        on_authorized: impl FnOnce(),
    ) -> Result<(Receipt, Option<Box<RawValue>>, Option<&'static str>), AuthError> {
        let (mut receipt, legacy) = match self
            .read_status_in_bound_tx(&mut tx, subject, address, actions_for)
            .await
        {
            Ok(status) => status,
            Err(error) => {
                return Err(self
                    .map_status_error(tx, query.access, subject, address, error)
                    .await);
            }
        };
        verify_locator(query.locator, subject.audience == Audience::Owner, &receipt)?;
        on_authorized();
        let (raw_message, waiting_reason) =
            hydrate_bound_in_tx(&mut tx, subject, address, &mut receipt).await?;
        tx.commit().await.map_err(Error::from).map_err(|error| {
            status_commit_error(legacy, caller(subject), &receipt.command_id, error)
        })?;
        Ok((receipt, raw_message, waiting_reason))
    }

    async fn read_status_in_bound_tx(
        &self,
        db: &mut PgConnection,
        subject: &CredentialIdentity,
        address: &ReceiptAddress,
        actions_for: impl FnOnce(&str) -> Vec<AgentAction>,
    ) -> Result<(Receipt, bool), Error> {
        if let Some(project) = address.project.as_deref() {
            lock_project_removal(db, project).await?;
        }
        if subject.audience == Audience::Owner {
            return self.read_owner_receipt(db, subject, address).await;
        }
        read_agent_receipt(db, subject, address, &actions_for(&address.method)).await
    }

    async fn read_owner_receipt(
        &self,
        db: &mut PgConnection,
        subject: &CredentialIdentity,
        address: &ReceiptAddress,
    ) -> Result<(Receipt, bool), Error> {
        let command_id: CommandId = address.command_id.parse()?;
        let scope = match address.project.as_deref() {
            Some(id) => Scope::Project {
                id,
                grant_generation: super::authorization::project_generation(db, subject, id).await?,
            },
            None => Scope::Installation,
        };
        let lookup = StatusLookup {
            authority_epoch: subject.epoch,
            caller: caller(subject),
            scope: CommandScope::Ordinary(scope),
            id: command_id,
        };
        let policy = InTxPolicy::Owner {
            credentials: self.credentials,
            subject,
            command_id,
        };
        read_status_in_tx(db, lookup, &policy).await
    }

    async fn map_status_error(
        &self,
        mut tx: Transaction<'static, Postgres>,
        access: &str,
        subject: &CredentialIdentity,
        address: &ReceiptAddress,
        error: Error,
    ) -> AuthError {
        if subject.audience != Audience::Owner
            || matches!(
                error,
                Error::ResultExpired | Error::ReceiptUnavailable { .. }
            )
        {
            return error.into();
        }
        let Ok(command_id) = address.command_id.parse::<CommandId>() else {
            return error.into();
        };
        if matches!(error, Error::Database(_)) {
            drop(tx);
            return self
                .credentials
                .owner_recovery_error(
                    access,
                    command_id,
                    address.project.as_deref(),
                    None,
                    error.into(),
                )
                .await;
        }
        let owned = owner_owns_command(
            &mut tx,
            (&subject.principal, &subject.id),
            command_id,
            address.project.as_deref(),
            self.primary.identity().incarnation,
        )
        .await;
        if matches!(owned, Ok(true)) {
            Error::receipt_unavailable(&address.command_id, error).into()
        } else {
            error.into()
        }
    }
}

fn verify_locator(
    locator: ReceiptLocator,
    owner: bool,
    receipt: &Receipt,
) -> Result<(), AuthError> {
    let ReceiptLocator::Operation(expected) = locator else {
        return Ok(());
    };
    if matches!(&receipt.outcome, ReceiptOutcome::Operation(op) if op.id == expected) {
        return Ok(());
    }
    Err(if owner {
        Error::receipt_unavailable(&receipt.command_id, Error::NotFound)
    } else {
        Error::NotFound
    }
    .into())
}

async fn hydrate_bound_in_tx(
    db: &mut PgConnection,
    subject: &CredentialIdentity,
    address: &ReceiptAddress,
    receipt: &mut Receipt,
) -> Result<(Option<Box<RawValue>>, Option<&'static str>), AuthError> {
    if address.method == "message_send" {
        let ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Payload(payload))) =
            &receipt.outcome
        else {
            return Ok((None, None));
        };
        let project = address.project.as_deref().ok_or(Error::InvalidInput);
        let raw = match project {
            Ok(project) => {
                read_message(
                    db,
                    &subject.principal,
                    project,
                    &receipt.command_id,
                    *payload,
                )
                .await
            }
            Err(error) => Err(error.into()),
        }
        .map_err(|error| map_hydration_error(&receipt.command_id, error))?;
        return Ok((Some(raw), None));
    }
    let waiting = receipts::hydrate_receipt_in_tx(db, subject, address, receipt)
        .await
        .map_err(|error| map_hydration_error(&receipt.command_id, error))?;
    Ok((None, waiting))
}

async fn read_message(
    db: &mut PgConnection,
    principal: &str,
    project: &str,
    command_id: &str,
    payload: uuid::Uuid,
) -> Result<Box<RawValue>, AuthError> {
    checklist_store_media_decisions::check_deletion_projection(db, principal, command_id).await?;
    Ok(read_live_message_payload(db, principal, project, command_id, payload).await?)
}

fn map_hydration_error(command_id: &str, error: AuthError) -> AuthError {
    match error {
        AuthError::Store(Error::ResultExpired) => error,
        error => Error::receipt_unavailable(command_id, error.into()).into(),
    }
}
