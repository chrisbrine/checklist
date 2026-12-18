//! Shared receipt body hydration, address lookup, and status-error helpers inside a caller transaction.

use super::{
    AddressLocator, CommandAddress, Receipt, ReceiptOutcome, find_command_address,
    owner_owns_command,
};
use crate::{
    CommandId, Operation, OperationState, PayloadBinding, ReceiptBody, Terminal,
    read_live_command_payload, read_live_message_payload,
};
use checklist_store_core::{AuthError, Error};
use serde_json::value::RawValue;
use sqlx::PgConnection;
use uuid::Uuid;

#[derive(Clone, Copy)]
pub struct BoundReceiptQuery<'a> {
    pub access: &'a str,
    pub locator: AddressLocator,
    pub project_hint: Option<&'a str>,
}

pub struct BoundReceiptRead {
    pub address: CommandAddress,
    pub receipt: Receipt,
    pub raw_message: Option<Box<RawValue>>,
    pub waiting_reason: Option<&'static str>,
    pub attachment_recovery: Option<serde_json::Value>,
}
pub struct BoundReceiptError {
    pub address: Option<CommandAddress>,
    pub error: AuthError,
}

impl BoundReceiptError {
    pub fn bare(error: impl Into<AuthError>) -> Self {
        Self {
            address: None,
            error: error.into(),
        }
    }
}

pub async fn locate_bound_address(
    db: &mut PgConnection,
    principal: &str,
    locator: AddressLocator,
    project_hint: Option<&str>,
) -> Result<CommandAddress, AuthError> {
    let address = find_command_address(db, principal, locator).await?;
    if project_hint.is_some_and(|hint| Some(hint) != address.project.as_deref()) {
        return Err(Error::NotFound.into());
    }
    Ok(address)
}

pub fn expected_operation(locator: AddressLocator) -> Option<Uuid> {
    match locator {
        AddressLocator::Operation(id) => Some(id),
        AddressLocator::Command(_) => None,
    }
}

pub fn recoverable_owner_command(
    owner: bool,
    address: &CommandAddress,
    error: &Error,
) -> Option<CommandId> {
    let skip = !owner
        || matches!(
            error,
            Error::ResultExpired | Error::ReceiptUnavailable { .. }
        );
    (!skip)
        .then(|| address.command_id.parse::<CommandId>().ok())
        .flatten()
}

pub async fn wrap_owned_status_error(
    db: &mut PgConnection,
    owner: (&str, &str),
    command_id: CommandId,
    address: &CommandAddress,
    incarnation: Uuid,
    error: Error,
) -> AuthError {
    let owned = owner_owns_command(
        db,
        owner,
        command_id,
        address.project.as_deref(),
        incarnation,
    )
    .await;
    if matches!(owned, Ok(true)) {
        Error::receipt_unavailable(&address.command_id, error).into()
    } else {
        error.into()
    }
}

pub fn receipt_body_mut(receipt: &mut Receipt) -> Option<&mut ReceiptBody> {
    match &mut receipt.outcome {
        ReceiptOutcome::Terminal(Terminal::Success(body))
        | ReceiptOutcome::Operation(Operation {
            state: OperationState::Succeeded(body),
            ..
        }) => Some(body),
        ReceiptOutcome::Terminal(Terminal::Failure { body, .. })
        | ReceiptOutcome::Operation(Operation {
            state: OperationState::Failed(Terminal::Failure { body, .. }),
            ..
        }) => body.as_mut(),
        _ => None,
    }
}

pub async fn hydrate_receipt_payload(
    db: &mut PgConnection,
    principal: &str,
    address: &CommandAddress,
    body: &mut ReceiptBody,
) -> Result<(), AuthError> {
    if let ReceiptBody::Payload(payload) = *body {
        let binding = PayloadBinding {
            principal,
            command_id: &address.command_id,
            project: address.project.as_deref(),
            method: &address.method,
            operation_id: address.operation_id,
        };
        *body = ReceiptBody::Inline(read_live_command_payload(db, binding, payload).await?);
    }
    Ok(())
}

pub async fn hydrate_message_payload(
    db: &mut PgConnection,
    principal: &str,
    address: &CommandAddress,
    receipt: &Receipt,
) -> Result<Option<Box<RawValue>>, AuthError> {
    let Some(payload) = terminal_message_payload(receipt) else {
        return Ok(None);
    };
    let project = address.project.as_deref().ok_or(Error::InvalidInput)?;
    Ok(Some(
        read_live_message_payload(db, principal, project, &receipt.command_id, payload).await?,
    ))
}

pub fn verify_operation_locator(
    expected: Option<Uuid>,
    owner: bool,
    receipt: &Receipt,
) -> Result<(), AuthError> {
    let Some(expected) = expected else {
        return Ok(());
    };
    if matches!(&receipt.outcome, ReceiptOutcome::Operation(op) if op.id == expected) {
        return Ok(());
    }
    let error = if owner {
        Error::receipt_unavailable(&receipt.command_id, Error::NotFound)
    } else {
        Error::NotFound
    };
    Err(error.into())
}

pub fn map_hydration_error(command_id: &str, error: AuthError) -> AuthError {
    match error {
        AuthError::Store(Error::ResultExpired) => error,
        error => Error::receipt_unavailable(command_id, error.into()).into(),
    }
}

pub fn is_pending_operation(receipt: &Receipt) -> bool {
    matches!(
        &receipt.outcome,
        ReceiptOutcome::Operation(op)
            if matches!(op.state, OperationState::Queued | OperationState::Running)
    )
}

pub fn terminal_message_payload(receipt: &Receipt) -> Option<Uuid> {
    match &receipt.outcome {
        ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Payload(id))) => Some(*id),
        _ => None,
    }
}
