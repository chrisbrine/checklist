//! Unified HTTP command decoding, receipt projection, and refusal formatting
//! shared by projects, owner settings, and media HTTP route stacks.

use crate::base::receipt::ReceiptKind;
use axum::{
    http::{Extensions, HeaderValue, StatusCode, header},
    response::Response,
};
use checklist_api_base::{
    ProjectResponse,
    headers::{auth_status_code, no_store, rule_status_code},
    http_reply::{error_envelope, project_no_store},
};
use checklist_store_admission::{
    CommandId, Interruption, Operation, OperationState, Receipt, ReceiptBody, ReceiptOutcome,
    Terminal,
};
use checklist_store_core::{AuthError, Error};
use serde_json::{Value, json};
use uuid::Uuid;

/// Target response projection and receipt-refusal context for one HTTP route call.
#[derive(Clone, Copy)]
pub(crate) struct Reply<'a> {
    pub(crate) project: ProjectResponse,
    pub(crate) ext: &'a Extensions,
    pub(crate) kind: ReceiptKind,
}

impl<'a> Reply<'a> {
    pub(crate) fn new(project: ProjectResponse, ext: &'a Extensions, kind: ReceiptKind) -> Self {
        Self { project, ext, kind }
    }

    pub(crate) fn unavailable(&self, id: &str, response: &Response) -> Response {
        crate::base::projected_receipt_response(id, response.status(), self.kind)
    }

    pub(crate) fn json(&self, status: StatusCode, wire: &Value) -> Response {
        project_no_store(self.project, self.ext, status, wire)
    }

    pub(crate) fn refuse(
        &self,
        status: StatusCode,
        (code, details): (&str, Value),
        id: Option<CommandId>,
        outcome: &str,
    ) -> Response {
        self.json(status, &error_wire(code, details, id, outcome))
    }

    /// Project a terminal or in-flight command receipt with `RECEIPT_UNAVAILABLE` fallback.
    pub(crate) fn project_receipt(
        &self,
        receipt: Receipt,
        admission: bool,
        waiting_reason: Option<String>,
    ) -> Result<Response, AuthError> {
        let command_id = receipt.command_id.parse::<CommandId>()?;
        match receipt.outcome {
            ReceiptOutcome::Terminal(terminal) => self.project_terminal(command_id, None, terminal),
            ReceiptOutcome::Operation(operation) => self.project_operation(
                (command_id, &receipt.command_id),
                operation,
                admission,
                waiting_reason,
            ),
            _ => Err(Error::receipt_unavailable(&receipt.command_id, Error::Conflict).into()),
        }
    }

    fn project_operation(
        &self,
        (command_id, wire_id): (CommandId, &str),
        operation: Operation,
        admission: bool,
        waiting_reason: Option<String>,
    ) -> Result<Response, AuthError> {
        let state = match operation.state {
            OperationState::Queued => "queued",
            OperationState::Running => "running",
            OperationState::Succeeded(body) => {
                return self.project_terminal(
                    command_id,
                    Some(operation.id),
                    Terminal::Success(body),
                );
            }
            OperationState::Failed(terminal) => {
                return self.project_terminal(command_id, Some(operation.id), terminal);
            }
            OperationState::Interrupted(reason) => {
                return Ok(self.project_interrupted(command_id, wire_id, &operation, reason));
            }
        };
        let mut data = json!({
            "id": operation.id,
            "state": state,
            "revision": operation.revision,
        });
        if let Some(reason) = waiting_reason {
            data["waiting_reason"] = json!(reason);
        }
        let wire = json!({
            "command_id": wire_id,
            "command_outcome": "accepted",
            "operation_id": operation.id,
            "data": data,
        });
        let mut response = (self.project)(self.ext, &wire);
        if !response.status().is_success() {
            return Ok(self.unavailable(wire_id, &response));
        }
        if admission {
            *response.status_mut() = StatusCode::ACCEPTED;
            response.headers_mut().insert(
                header::LOCATION,
                HeaderValue::from_str(&format!("/v1/operations/{}", operation.id))
                    .map_err(|_| Error::receipt_unavailable(wire_id, Error::Conflict))?,
            );
        }
        no_store(&mut response);
        Ok(response)
    }

    fn project_interrupted(
        &self,
        command_id: CommandId,
        wire_id: &str,
        operation: &Operation,
        reason: Interruption,
    ) -> Response {
        let code = match reason {
            Interruption::Interrupted => "OPERATION_INTERRUPTED",
            Interruption::Restored => "OPERATION_RESTORED",
        };
        let outcome = if operation.outcome_unknown {
            "unknown"
        } else {
            "rejected"
        };
        let details = json!({
            "operation_id": operation.id,
            "recoverable": operation.recoverable,
        });
        let response = self.refuse(
            StatusCode::CONFLICT,
            (code, details),
            Some(command_id),
            outcome,
        );
        if response.status() == StatusCode::CONFLICT {
            response
        } else {
            self.unavailable(wire_id, &response)
        }
    }

    fn project_terminal(
        &self,
        command_id: CommandId,
        operation_id: Option<Uuid>,
        terminal: Terminal,
    ) -> Result<Response, AuthError> {
        let (mut wire, status) = match terminal {
            Terminal::Success(ReceiptBody::Inline(data)) => (
                json!({
                    "data": data,
                    "command_id": command_id.as_uuid(),
                    "command_outcome": "succeeded",
                }),
                None,
            ),
            Terminal::Failure { code, body } => {
                let details = match body {
                    Some(ReceiptBody::Inline(data)) => data,
                    _ => json!({}),
                };
                let wire = error_wire(&code, details, Some(command_id), "rejected");
                (wire, Some(rule_status_code(&code)))
            }
            _ => {
                return Err(
                    Error::receipt_unavailable(&command_id.to_string(), Error::Conflict).into(),
                );
            }
        };
        if let Some(operation_id) = operation_id {
            wire["operation_id"] = json!(operation_id);
        }
        let mut response = (self.project)(self.ext, &wire);
        if !response.status().is_success() {
            return Ok(self.unavailable(&command_id.to_string(), &response));
        }
        if let Some(status) = status {
            *response.status_mut() = status;
        }
        no_store(&mut response);
        Ok(response)
    }

    /// Format a store/auth refusal consistently for media and project/settings routes.
    pub(crate) fn reject_auth(
        &self,
        error: AuthError,
        id: Option<CommandId>,
        owner_human_required: bool,
        only_id_on_admission_required: bool,
    ) -> Response {
        if let Some(refusal) = crate::base::auth_receipt_response(&error, self.kind) {
            return refusal;
        }
        let status = auth_status_code(&error);
        let code = if owner_human_required && matches!(error, AuthError::Store(Error::Unauthorized))
        {
            "HUMAN_CHANNEL_REQUIRED"
        } else {
            error.code()
        };
        let details = if matches!(error, AuthError::Store(Error::CursorReset)) {
            json!({ "reason": "projection_invalidated" })
        } else {
            json!({})
        };
        let id = if only_id_on_admission_required {
            id.filter(|_| matches!(error, AuthError::Store(Error::AdmissionRequired)))
        } else {
            id.filter(|_| !matches!(error, AuthError::Store(Error::OwnerProofRefused)))
        };
        self.refuse(status, (code, details), id, "unknown")
    }
}

mod parse;
pub(crate) use parse::{
    ParsedWrite, match_command_ids, parse_write_command, read_command_object, resolve_command_id,
    take_project_id,
};

pub(crate) fn error_wire(
    code: &str,
    details: Value,
    id: Option<CommandId>,
    outcome: &str,
) -> Value {
    let id = id
        .filter(|_| code != "OWNER_PROOF_REFUSED")
        .map(CommandId::as_uuid);
    error_envelope(code, details, id, outcome)
}
