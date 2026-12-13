use super::{cache, error_wire, refuse};
use crate::base::receipt::ReceiptKind;
use crate::identity::ProjectResponse;
use axum::{
    http::{Extensions, HeaderValue, StatusCode, header},
    response::Response,
};
use checklist_store_admission::{
    CommandId, Interruption, Operation, OperationState, Receipt, ReceiptBody, ReceiptOutcome,
    Terminal,
};
use checklist_store_core::{AuthError, Error};
use serde_json::json;
use uuid::Uuid;

/// Where a receipt reply goes and which read its refusal advises.
pub(super) struct Reply<'a> {
    pub project: ProjectResponse,
    pub ext: &'a Extensions,
    pub kind: ReceiptKind,
}

impl<'a> Reply<'a> {
    pub(super) fn new(project: ProjectResponse, ext: &'a Extensions, kind: ReceiptKind) -> Self {
        Self { project, ext, kind }
    }

    fn unavailable(&self, id: &str, response: &Response) -> Response {
        crate::base::projected_receipt_response(id, response.status(), self.kind)
    }
}

pub(super) fn project_receipt(
    reply: &Reply<'_>,
    receipt: Receipt,
    admission: bool,
) -> Result<Response, AuthError> {
    let command_id = receipt.command_id.parse::<CommandId>()?;
    match receipt.outcome {
        ReceiptOutcome::Terminal(terminal) => terminal_response(reply, command_id, None, terminal),
        ReceiptOutcome::Operation(operation) => operation_response(
            reply,
            (command_id, &receipt.command_id),
            operation,
            admission,
        ),
        _ => Err(Error::receipt_unavailable(&receipt.command_id, Error::Conflict).into()),
    }
}

fn operation_response(
    reply: &Reply<'_>,
    (command_id, wire_id): (CommandId, &str),
    operation: Operation,
    admission: bool,
) -> Result<Response, AuthError> {
    let state = match operation.state {
        OperationState::Queued => "queued",
        OperationState::Running => "running",
        OperationState::Succeeded(body) => {
            return terminal_response(
                reply,
                command_id,
                Some(operation.id),
                Terminal::Success(body),
            );
        }
        OperationState::Failed(terminal) => {
            return terminal_response(reply, command_id, Some(operation.id), terminal);
        }
        OperationState::Interrupted(reason) => {
            let code = match reason {
                Interruption::Interrupted => "OPERATION_INTERRUPTED",
                Interruption::Restored => "OPERATION_RESTORED",
            };
            let outcome = if operation.outcome_unknown {
                "unknown"
            } else {
                "rejected"
            };
            let response = refuse(
                reply.project,
                reply.ext,
                StatusCode::CONFLICT,
                (
                    code,
                    json!({"operation_id":operation.id,
                "recoverable":operation.recoverable}),
                ),
                Some(command_id),
                outcome,
            );
            return Ok(if response.status() == StatusCode::CONFLICT {
                response
            } else {
                reply.unavailable(wire_id, &response)
            });
        }
    };
    let data = json!({"command_id":wire_id,"command_outcome":"accepted","operation_id":operation.id,
        "data":{"id":operation.id,"state":state,"revision":operation.revision}});
    let mut response = (reply.project)(reply.ext, &data);
    if !response.status().is_success() {
        return Ok(reply.unavailable(wire_id, &response));
    }
    if admission {
        *response.status_mut() = StatusCode::ACCEPTED;
        response.headers_mut().insert(
            header::LOCATION,
            HeaderValue::from_str(&format!("/v1/operations/{}", operation.id))
                .map_err(|_| Error::receipt_unavailable(wire_id, Error::Conflict))?,
        );
    }
    cache(&mut response, "no-store");
    Ok(response)
}

fn terminal_response(
    reply: &Reply<'_>,
    command_id: CommandId,
    operation_id: Option<Uuid>,
    terminal: Terminal,
) -> Result<Response, AuthError> {
    let (mut wire, status) = match terminal {
        Terminal::Success(ReceiptBody::Inline(data)) => (
            json!({"data":data,"command_id":command_id.as_uuid(),"command_outcome":"succeeded"}),
            None,
        ),
        Terminal::Failure { code, body } => {
            let details = if let Some(ReceiptBody::Inline(data)) = body {
                data
            } else {
                json!({})
            };
            let wire = error_wire(&code, details, Some(command_id), "rejected");
            (wire, Some(rule_status(&code)))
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
    let mut response = (reply.project)(reply.ext, &wire);
    if !response.status().is_success() {
        return Ok(reply.unavailable(&command_id.to_string(), &response));
    }
    if let Some(status) = status {
        *response.status_mut() = status;
    }
    cache(&mut response, "no-store");
    Ok(response)
}

pub(super) fn rule_status(code: &str) -> StatusCode {
    match code {
        "PROJECTION_BUSY" => StatusCode::TOO_MANY_REQUESTS,
        "REVISION_REQUIRED" => StatusCode::PRECONDITION_REQUIRED,
        "REVISION_CONFLICT" => StatusCode::PRECONDITION_FAILED,
        "NOT_FOUND" => StatusCode::NOT_FOUND,
        "INVALID_INPUT" => StatusCode::BAD_REQUEST,
        "FORBIDDEN" | "HUMAN_CHANNEL_REQUIRED" | "POLICY_DENIED" => StatusCode::FORBIDDEN,
        "RESULT_TOO_LARGE" => StatusCode::PAYLOAD_TOO_LARGE,
        "CONTEXT_CHANGE_UNAVAILABLE" => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::CONFLICT,
    }
}

#[cfg(test)]
mod tests;
