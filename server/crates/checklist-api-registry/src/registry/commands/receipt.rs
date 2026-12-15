use super::{
    super::{ActiveReceiptWait, ReceiptWaitDeadline, Registry},
    agent_actions,
};
use super::{bulk_wire, is_bulk_receipt};
use axum::{
    http::{Extensions, HeaderValue, StatusCode, header},
    response::Response,
};
use checklist_api::activity::StreamAuthority;
use checklist_api::base::{
    explained_receipt_response, projected_receipt_response,
    receipt::{ReceiptFault, ReceiptKind, bound_receipt},
};
use checklist_store_admission::{OperationState, Receipt, ReceiptOutcome, Terminal};
use checklist_store_core::{AuthError, Error};
use checklist_store_projects::ReadError;
use checklist_store_runtime::identity::{BoundReceiptQuery, ReceiptAddress, ReceiptLocator};
use serde_json::{Value, json};
use std::{
    sync::{Arc, OnceLock},
    time::Duration,
};
use terminal::wire_terminal;
use wait::wait_for_receipt;

impl Registry {
    pub(in crate::registry) async fn message_wire(
        &self,
        access: &str,
        project: Option<&str>,
        receipt: &Receipt,
    ) -> Result<Option<String>, AuthError> {
        let Some(body) = self
            .0
            .config
            .identity
            .raw_bound_message(access, project, receipt)
            .await?
        else {
            return Ok(None);
        };
        format_message_wire(&receipt.command_id, &body).map(Some)
    }

    async fn bound_receipt(
        &self,
        access: &str,
        locator: ReceiptLocator,
        project_hint: Option<&str>,
        protection: &ReceiptWaitProtection<'_>,
    ) -> Result<BoundReceipt, AuthError> {
        let owner = access.starts_with("owner.access.");
        let query = BoundReceiptQuery {
            access,
            locator,
            project_hint,
        };
        let identity = &self.0.config.identity;
        match identity
            .read_bound_receipt(query, agent_actions, || protection.authorize())
            .await
        {
            Ok(read) => {
                self.ensure_receipt_cover(access, &read.address, protection, owner)
                    .await?;
                let raw = read
                    .raw_message
                    .map(|body| format_message_wire(&read.receipt.command_id, &body))
                    .transpose()?;
                Ok((read.receipt, raw, read.waiting_reason))
            }
            Err(failure) => {
                if let Some(address) = failure.address
                    && needs_error_coverage(&failure.error, owner)
                {
                    self.ensure_receipt_cover(access, &address, protection, owner)
                        .await?;
                }
                Err(failure.error)
            }
        }
    }

    async fn ensure_receipt_cover(
        &self,
        access: &str,
        address: &ReceiptAddress,
        protection: &ReceiptWaitProtection<'_>,
        owner: bool,
    ) -> Result<(), AuthError> {
        if protection.proof.get().is_some() {
            return Ok(());
        }
        let actions: Arc<[_]> = if owner {
            Vec::new()
        } else {
            agent_actions(&address.method)
        }
        .into();
        let address = Arc::new(address.clone());
        match self
            .receipt_response_authority(access, address.clone(), Some(actions))
            .await
        {
            Ok(authority) => {
                protection.proof.get_or_init(|| authority);
                Ok(())
            }
            Err(AuthError::Store(Error::Unauthorized)) if owner => {
                let authority = self
                    .receipt_response_authority(access, address.clone(), None)
                    .await?;
                protection.proof.get_or_init(|| authority);
                Err(Error::receipt_unavailable(&address.command_id, Error::Unauthorized).into())
            }
            Err(error) => Err(error),
        }
    }

    pub(in crate::registry) async fn await_receipt(
        &self,
        access: &str,
        locator: ReceiptLocator,
        project: Option<&str>,
        wait: Option<Duration>,
        transport: Option<&ReceiptWaitDeadline>,
    ) -> (Result<WaitedReceipt, AuthError>, Option<StreamAuthority>) {
        let protection = ReceiptWaitProtection::new(wait, transport);
        let result = wait_for_receipt(
            || self.bound_receipt(access, locator, project, &protection),
            self.0.wakes.clone(),
            wait,
        )
        .await;
        let proof = protection.proof.into_inner();
        let result = match result {
            Err(AuthError::Store(Error::ReceiptUnavailable { cause, .. })) if proof.is_none() => {
                Err((*cause).into())
            }
            result => result,
        };
        (result, proof)
    }

    pub(in crate::registry) fn receipt_response(
        &self,
        ext: &Extensions,
        receipt: Receipt,
        admitted: bool,
        waited: Option<bool>,
    ) -> Response {
        self.receipt_with_wait(ext, receipt, admitted, waited, None)
    }

    pub(super) fn receipt_with_wait(
        &self,
        ext: &Extensions,
        receipt: Receipt,
        admitted: bool,
        waited: Option<bool>,
        waiting_reason: Option<&str>,
    ) -> Response {
        let (status, mut value) = wire_receipt(receipt, admitted, waited, waiting_reason);
        let id = value["command_id"]
            .as_str()
            .expect("wire receipt command ID")
            .to_owned();
        let kind = ReceiptKind::of_receipt(&value);
        if is_bulk_receipt(&value) {
            let raw = bulk_wire(value, super::super::BOUNDED_RAW_BYTES);
            return self.raw_receipt(ext, raw, (&id, kind));
        }
        if !bound_receipt(&mut value) {
            return explained_receipt_response(&id, ReceiptFault::TooLarge, kind);
        }
        let mut response = (self.0.respond)(ext, &value);
        if !response.status().is_success() {
            return projected_receipt_response(&id, response.status(), kind);
        }
        *response.status_mut() = status;
        super::super::no_store(&mut response);
        if status == StatusCode::ACCEPTED
            && response.status() == status
            && let Some(id) = value["operation_id"].as_str()
            && let Ok(location) = HeaderValue::from_str(&format!("/v1/operations/{id}"))
        {
            response.headers_mut().insert(header::LOCATION, location);
        }
        response
    }

    pub(super) fn raw_receipt(&self, ext: &Extensions, raw: String, to: Target<'_>) -> Response {
        let response = self.raw(ext, raw);
        if response.status().is_success() {
            response
        } else {
            projected_receipt_response(to.0, response.status(), to.1)
        }
    }
}

type Target<'a> = (&'a str, ReceiptKind);
type BoundReceipt = (Receipt, Option<String>, Option<&'static str>);
type WaitedReceipt = (Receipt, Option<String>, Option<bool>, Option<&'static str>);

struct ReceiptWaitProtection<'a> {
    transport: Option<&'a ReceiptWaitDeadline>,
    active: OnceLock<ActiveReceiptWait<'a>>,
    proof: OnceLock<StreamAuthority>,
}

impl<'a> ReceiptWaitProtection<'a> {
    fn new(wait: Option<Duration>, transport: Option<&'a ReceiptWaitDeadline>) -> Self {
        Self {
            transport: transport.filter(|_| wait.is_some_and(|duration| !duration.is_zero())),
            active: OnceLock::new(),
            proof: OnceLock::new(),
        }
    }

    fn authorize(&self) {
        if let Some(transport) = self.transport {
            self.active.get_or_init(|| transport.begin());
        }
    }
}

fn format_message_wire(
    command_id: &str,
    body: &serde_json::value::RawValue,
) -> Result<String, AuthError> {
    let id = serde_json::to_string(command_id)
        .map_err(|_| Error::receipt_unavailable(command_id, Error::Conflict))?;
    Ok(format!(
        "{{\"command_id\":{id},\"command_outcome\":\"succeeded\",\"data\":{}}}",
        body.get()
    ))
}

fn needs_error_coverage(error: &AuthError, owner: bool) -> bool {
    matches!(
        error,
        AuthError::Store(Error::ReceiptUnavailable { .. } | Error::ResultExpired)
    ) || (owner && matches!(error, AuthError::Store(Error::Unauthorized)))
}

pub(in crate::registry) fn media_error(error: checklist_store_media_authoring::Fault) -> ReadError {
    match error {
        checklist_store_media_authoring::Fault::Auth(error) => ReadError::Auth(error),
        checklist_store_media_authoring::Fault::Rule(code, details) => {
            ReadError::Rule(code, details)
        }
    }
}

pub(in crate::registry) fn wire_receipt(
    receipt: Receipt,
    admitted: bool,
    waited: Option<bool>,
    waiting_reason: Option<&str>,
) -> (StatusCode, Value) {
    let id = receipt.command_id;
    let (status, mut value) = match receipt.outcome {
        ReceiptOutcome::Terminal(terminal) => wire_terminal(&id, terminal),
        ReceiptOutcome::Operation(operation) => {
            let (status, mut value) = match operation.state {
                OperationState::Queued | OperationState::Running => {
                    let state = if operation.state == OperationState::Queued {
                        "queued"
                    } else {
                        "running"
                    };
                    (
                        if admitted {
                            StatusCode::ACCEPTED
                        } else {
                            StatusCode::OK
                        },
                        json!({
                            "command_id":id,"command_outcome":if operation.outcome_unknown { "unknown" } else { "accepted" },
                            "data":{"id":operation.id,"state":state,"revision":operation.revision},
                        }),
                    )
                }
                OperationState::Succeeded(body) => wire_terminal(&id, Terminal::Success(body)),
                OperationState::Failed(terminal) => wire_terminal(&id, terminal),
                OperationState::Interrupted(reason) => {
                    let code = match reason {
                        checklist_store_admission::Interruption::Interrupted => {
                            "OPERATION_INTERRUPTED"
                        }
                        checklist_store_admission::Interruption::Restored => "OPERATION_RESTORED",
                    };
                    (
                        StatusCode::CONFLICT,
                        json!({"command_id":id,
                            "command_outcome":if operation.outcome_unknown {"unknown"} else {"rejected"},
                            "error":{"code":code,"details":{"recoverable":operation.recoverable}}
                        }),
                    )
                }
            };
            value["operation_id"] = json!(operation.id);
            (status, value)
        }
        ReceiptOutcome::HistoricalStatus { state } => (
            StatusCode::OK,
            json!({
                "command_id":id,"data":{"state":state},"command_outcome":"historical"
            }),
        ),
    };
    if let Some(finished) = waited {
        value["wait"] = json!({"finished":finished});
    }
    if let Some(reason) = waiting_reason {
        value["data"]["waiting_reason"] = json!(reason);
    }
    (status, value)
}

#[cfg(test)]
mod pg_fixture;
#[cfg(test)]
mod pg_tests;
mod terminal;
#[cfg(test)]
mod tests;
mod wait;
#[cfg(test)]
mod wait_tests;
