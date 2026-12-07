use super::{Routes, cache, error_wire, refuse};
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

pub(super) fn project_receipt(
    routes: &Routes,
    ext: &Extensions,
    receipt: Receipt,
    admission: bool,
) -> Result<Response, AuthError> {
    let command_id = receipt.command_id.parse::<CommandId>()?;
    match receipt.outcome {
        ReceiptOutcome::Terminal(terminal) => {
            terminal_response(routes, ext, command_id, None, terminal)
        }
        ReceiptOutcome::Operation(operation) => operation_response(
            routes,
            ext,
            command_id,
            &receipt.command_id,
            operation,
            admission,
        ),
        _ => Err(Error::receipt_unavailable(&receipt.command_id, Error::Conflict).into()),
    }
}

fn operation_response(
    routes: &Routes,
    ext: &Extensions,
    command_id: CommandId,
    wire_id: &str,
    operation: Operation,
    admission: bool,
) -> Result<Response, AuthError> {
    let state = match operation.state {
        OperationState::Queued => "queued",
        OperationState::Running => "running",
        OperationState::Succeeded(body) => {
            return terminal_response(
                routes,
                ext,
                command_id,
                Some(operation.id),
                Terminal::Success(body),
            );
        }
        OperationState::Failed(terminal) => {
            return terminal_response(routes, ext, command_id, Some(operation.id), terminal);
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
                routes,
                ext,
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
                crate::base::receipt_unavailable_response(wire_id)
            });
        }
    };
    let data = json!({"command_id":wire_id,"command_outcome":"accepted","operation_id":operation.id,
        "data":{"id":operation.id,"state":state,"revision":operation.revision}});
    let mut response = (routes.project)(ext, &data);
    if !response.status().is_success() {
        return Ok(crate::base::receipt_unavailable_response(wire_id));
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
    routes: &Routes,
    ext: &Extensions,
    command_id: CommandId,
    operation_id: Option<Uuid>,
    terminal: Terminal,
) -> Result<Response, AuthError> {
    match terminal {
        Terminal::Success(ReceiptBody::Inline(data)) => {
            let mut wire = json!({"data":data,"command_id":command_id.as_uuid(),"command_outcome":"succeeded"});
            if let Some(operation_id) = operation_id {
                wire["operation_id"] = json!(operation_id);
            }
            let mut response = (routes.project)(ext, &wire);
            if !response.status().is_success() {
                return Ok(crate::base::receipt_unavailable_response(
                    &command_id.to_string(),
                ));
            }
            cache(&mut response, "no-store");
            Ok(response)
        }
        Terminal::Failure { code, body } => {
            let details = if let Some(ReceiptBody::Inline(data)) = body {
                data
            } else {
                json!({})
            };
            let mut wire = error_wire(&code, details, Some(command_id), "rejected");
            if let Some(operation_id) = operation_id {
                wire["operation_id"] = json!(operation_id);
            }
            let mut response = (routes.project)(ext, &wire);
            if !response.status().is_success() {
                return Ok(crate::base::receipt_unavailable_response(
                    &command_id.to_string(),
                ));
            }
            *response.status_mut() = rule_status(&code);
            cache(&mut response, "no-store");
            Ok(response)
        }
        _ => Err(Error::receipt_unavailable(&command_id.to_string(), Error::Conflict).into()),
    }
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
