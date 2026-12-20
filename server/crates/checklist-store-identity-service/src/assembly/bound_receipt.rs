mod policy;

use super::{AgentAction, ReadContext, ReceiptAddress, audience, caller, receipts};
use checklist_domain::identity::Audience;
use checklist_store_admission::{
    BoundReceiptError, BoundReceiptQuery, BoundReceiptRead, CommandId, CommandScope, Receipt,
    Scope, StatusLookup, expected_operation, hydrate_message_payload, locate_bound_address,
    lock_project_removal, lock_store_removal, map_hydration_error, read_status_in_tx,
    recoverable_owner_command, status_commit_error, terminal_message_payload,
    verify_operation_locator, wrap_owned_status_error,
};
use checklist_store_core::{AuthError, Error, Lane};
use checklist_store_identity::CredentialIdentity;
use policy::{InTxPolicy, read_agent_receipt};
use serde_json::{Value, value::RawValue};
use sqlx::{PgConnection, Postgres, Transaction};

impl ReadContext<'_> {
    /// Resolve, authorize, lock and hydrate one caller receipt inside a single authenticated transaction.
    pub async fn read_bound_receipt(
        &self,
        query: BoundReceiptQuery<'_>,
        actions_for: impl FnOnce(&str) -> Vec<AgentAction>,
        on_authorized: impl FnOnce(),
    ) -> Result<BoundReceiptRead, BoundReceiptError> {
        let audience = audience(query.access).map_err(BoundReceiptError::bare)?;
        let (mut tx, state) = self
            .primary
            .begin(Lane::Read)
            .await
            .map_err(BoundReceiptError::bare)?;
        lock_store_removal(&mut tx)
            .await
            .map_err(BoundReceiptError::bare)?;
        let subject = self
            .credentials
            .check_access(&mut tx, query.access, audience, state.authority_epoch)
            .await
            .map_err(BoundReceiptError::bare)?;
        let address = locate_bound_address(
            &mut tx,
            &subject.principal,
            query.locator,
            query.project_hint,
        )
        .await
        .map_err(BoundReceiptError::bare)?;
        match self
            .finish_bound_receipt(tx, (query, &subject, &address), actions_for, on_authorized)
            .await
        {
            Ok((receipt, raw_message, waiting_reason, attachment_recovery)) => {
                Ok(BoundReceiptRead {
                    address,
                    receipt,
                    raw_message,
                    waiting_reason,
                    attachment_recovery,
                })
            }
            Err(error) => Err(BoundReceiptError {
                address: Some(address),
                error,
            }),
        }
    }

    async fn finish_bound_receipt(
        &self,
        mut tx: Transaction<'static, Postgres>,
        (query, subject, address): (BoundReceiptQuery<'_>, &CredentialIdentity, &ReceiptAddress),
        actions_for: impl FnOnce(&str) -> Vec<AgentAction>,
        on_authorized: impl FnOnce(),
    ) -> Result<
        (
            Receipt,
            Option<Box<RawValue>>,
            Option<&'static str>,
            Option<Value>,
        ),
        AuthError,
    > {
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
        let expected = expected_operation(query.locator);
        verify_operation_locator(expected, subject.audience == Audience::Owner, &receipt)?;
        on_authorized();
        let (raw_message, waiting_reason, attachment_recovery) =
            hydrate_bound_in_tx(&mut tx, subject, address, &mut receipt).await?;
        tx.commit().await.map_err(Error::from).map_err(|error| {
            status_commit_error(legacy, caller(subject), &receipt.command_id, error)
        })?;
        Ok((receipt, raw_message, waiting_reason, attachment_recovery))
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
        if subject.audience != Audience::Owner {
            return read_agent_receipt(db, subject, address, &actions_for(&address.method)).await;
        }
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
        let Some(command_id) =
            recoverable_owner_command(subject.audience == Audience::Owner, address, &error)
        else {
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
        wrap_owned_status_error(
            &mut tx,
            (&subject.principal, &subject.id),
            command_id,
            address,
            self.primary.identity().incarnation,
            error,
        )
        .await
    }
}

async fn hydrate_bound_in_tx(
    db: &mut PgConnection,
    subject: &CredentialIdentity,
    address: &ReceiptAddress,
    receipt: &mut Receipt,
) -> Result<(Option<Box<RawValue>>, Option<&'static str>, Option<Value>), AuthError> {
    if address.method == "message_send" {
        if terminal_message_payload(receipt).is_none() {
            return Ok((None, None, None));
        }
        let raw = async {
            checklist_store_media_decisions::check_deletion_projection(
                db,
                &subject.principal,
                &receipt.command_id,
            )
            .await?;
            hydrate_message_payload(db, &subject.principal, address, receipt).await
        }
        .await
        .map_err(|error| map_hydration_error(&receipt.command_id, error))?;
        return Ok((raw, None, None));
    }
    let (waiting, recovery) = receipts::hydrate_receipt_in_tx(db, subject, address, receipt)
        .await
        .map_err(|error| map_hydration_error(&receipt.command_id, error))?;
    Ok((None, waiting, recovery))
}
