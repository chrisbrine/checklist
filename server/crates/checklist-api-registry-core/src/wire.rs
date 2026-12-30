mod response;

use crate::{BOUNDED_RAW_BYTES, terminal::wire_terminal};
use axum::{http::StatusCode, response::Response};
pub use checklist_api_base::receipt::{bulk_wire, is_bulk_receipt};
use checklist_api_base::stream::StreamAuthority;
use checklist_api_base::{
    mcp::reconciliation::{
        ReconciliationContext, addressed_error_json, decorate_receipt_wire,
        explained_receipt_response_with_reconciliation, explained_receipt_with_reconciliation,
        splice_raw_receipt,
    },
    projected_receipt_response,
    receipt::{ReceiptFault, ReceiptKind, bound_receipt},
};
use checklist_store_admission::{OperationState, Receipt, ReceiptOutcome, Terminal};
use checklist_store_core::{AuthError, Error};
use checklist_store_projects::ReadError;
use checklist_store_runtime::identity::ReceiptAddress;
use serde_json::{Value, json};
use std::time::Duration;

pub type BoundReceipt = (Receipt, Option<String>, Option<&'static str>);
pub type WaitedReceipt = (Receipt, Option<String>, Option<bool>, Option<&'static str>);

pub struct AwaitedReceipt {
    pub result: Result<WaitedReceipt, AuthError>,
    pub authority: Option<StreamAuthority>,
    pub address: Option<ReceiptAddress>,
    pub attachment_recovery: Option<Value>,
}

/// The explained refusal for a receipt the store could not read.
pub fn receipt_refusal(id: &str, cause: &Error) -> Response {
    checklist_api_base::store_receipt_response(
        id,
        (cause.code(), cause.sqlstate()),
        ReceiptKind::Command,
    )
}

pub fn admission_refusal(error: &ReadError) -> bool {
    matches!(
        error,
        ReadError::Auth(AuthError::Store(Error::AdmissionRequired))
            | ReadError::Rule("COMMAND_ADMISSION_REQUIRED", _)
    )
}

pub fn command_refusal_wire(id: &str, error: &ReadError) -> Option<Value> {
    let (code, details) = if admission_refusal(error) {
        (
            "COMMAND_ADMISSION_REQUIRED",
            json!({"field":"command_id","next_step":"Omit command_id for a new command, or call command_status to check a prior command."}),
        )
    } else if matches!(
        error,
        ReadError::Auth(AuthError::Store(Error::EffectRequiresReconciliation))
            | ReadError::Rule("EFFECT_REQUIRES_RECONCILIATION", _)
    ) {
        (
            "EFFECT_REQUIRES_RECONCILIATION",
            json!({"command_id":id,"next_step":"Call command_status or inspect the target record before retrying with this command_id."}),
        )
    } else if matches!(
        error,
        ReadError::Auth(AuthError::Store(Error::Interrupted))
            | ReadError::Rule("OPERATION_INTERRUPTED", _)
    ) {
        (
            "OPERATION_INTERRUPTED",
            json!({"command_id":id,"next_step":"Call command_status or inspect the target record before retrying with this command_id."}),
        )
    } else {
        return None;
    };
    Some(
        json!({"command_id":id,"command_outcome":"unknown","error":{"code":code,"details":details}}),
    )
}

const DEFAULT_WAIT_SECONDS: f64 = 45.0;

pub fn wait_duration(seconds: f64) -> Result<Duration, Error> {
    if !seconds.is_finite() || seconds < 0.0 {
        return Err(Error::InvalidInput);
    }
    Ok(Duration::from_secs_f64(seconds.min(DEFAULT_WAIT_SECONDS)))
}

pub fn address_ctx<'a>(
    address: Option<&'a ReceiptAddress>,
    op: Option<&'a str>,
    audience: Option<&'a str>,
) -> ReconciliationContext<'a> {
    ReconciliationContext {
        method: address.map(|a| a.method.as_str()),
        project_id: address.and_then(|a| a.project.as_deref()),
        command_id: address.map(|a| a.command_id.as_str()),
        operation_id: op,
        audience,
    }
}

pub fn decorate_addressed_receipt(
    value: &mut Value,
    address: Option<&ReceiptAddress>,
    audience: Option<&str>,
    ar: Option<Value>,
) {
    let op = address
        .and_then(|a| a.operation_id)
        .map(|id| id.to_string());
    decorate_receipt_wire(value, &address_ctx(address, op.as_deref(), audience), ar);
}

pub fn inject_raw_reconciliation(
    raw: String,
    address: Option<&ReceiptAddress>,
    audience: Option<&str>,
) -> String {
    let op = address
        .and_then(|a| a.operation_id)
        .map(|id| id.to_string());
    splice_raw_receipt(
        raw,
        &address_ctx(address, op.as_deref(), audience),
        BOUNDED_RAW_BYTES,
    )
}

pub fn addressed_error_body(
    error: &AuthError,
    address: Option<&ReceiptAddress>,
    audience: Option<&str>,
) -> Value {
    let op = address
        .and_then(|a| a.operation_id)
        .map(|id| id.to_string());
    let ctx = address_ctx(address, op.as_deref(), audience);
    if let AuthError::Store(Error::ReceiptUnavailable { command_id, cause }) = error {
        return explained_receipt_with_reconciliation(
            command_id,
            ReceiptFault::from_cause(cause.code(), cause.sqlstate()),
            &ctx,
        );
    }
    let sqlstate = match error {
        AuthError::Store(e) => e.sqlstate(),
        _ => None,
    };
    addressed_error_json(error.code(), sqlstate, &ctx)
}

pub fn format_message_wire(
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

pub fn media_error(error: checklist_store_media_authoring::Fault) -> ReadError {
    match error {
        checklist_store_media_authoring::Fault::Auth(error) => ReadError::Auth(error),
        checklist_store_media_authoring::Fault::Rule(code, details) => {
            ReadError::Rule(code, details)
        }
    }
}

pub fn wire_receipt(
    receipt: Receipt,
    admitted: bool,
    waited: Option<bool>,
    waiting_reason: Option<&str>,
) -> (StatusCode, Value) {
    let id = receipt.command_id;
    let (status, mut value) = match receipt.outcome {
        ReceiptOutcome::Terminal(terminal) => wire_terminal(&id, terminal),
        ReceiptOutcome::Operation(operation) => wire_operation(&id, admitted, operation),
        ReceiptOutcome::HistoricalStatus { state } => (
            StatusCode::OK,
            json!({"command_id":id,"data":{"state":state},"command_outcome":"historical"}),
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

fn wire_operation(
    id: &str,
    admitted: bool,
    operation: checklist_store_admission::Operation,
) -> (StatusCode, Value) {
    let (status, mut value) = match operation.state {
        OperationState::Queued | OperationState::Running => {
            let state = if operation.state == OperationState::Queued {
                "queued"
            } else {
                "running"
            };
            let outcome = if operation.outcome_unknown {
                "unknown"
            } else {
                "accepted"
            };
            let code = if admitted {
                StatusCode::ACCEPTED
            } else {
                StatusCode::OK
            };
            (
                code,
                json!({
                    "command_id": id,
                    "command_outcome": outcome,
                    "data": {"id": operation.id, "state": state, "revision": operation.revision},
                }),
            )
        }
        OperationState::Succeeded(body) => wire_terminal(id, Terminal::Success(body)),
        OperationState::Failed(terminal) => wire_terminal(id, terminal),
        OperationState::Interrupted(reason) => {
            let code = match reason {
                checklist_store_admission::Interruption::Interrupted => "OPERATION_INTERRUPTED",
                checklist_store_admission::Interruption::Restored => "OPERATION_RESTORED",
            };
            let outcome = if operation.outcome_unknown {
                "unknown"
            } else {
                "rejected"
            };
            (
                StatusCode::CONFLICT,
                json!({
                    "command_id": id,
                    "command_outcome": outcome,
                    "error": {"code": code, "details": {"recoverable": operation.recoverable}},
                }),
            )
        }
    };
    value["operation_id"] = json!(operation.id);
    (status, value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bare_interrupted_refusal_reports_unknown_outcome_with_command_id() {
        let id = "11111111-1111-4111-8111-111111111111";
        let wire = command_refusal_wire(id, &ReadError::Auth(AuthError::Store(Error::Interrupted)))
            .expect("interrupted refusal wire");
        assert_eq!(wire["command_id"], id);
        assert_eq!(wire["command_outcome"], "unknown");
        assert_eq!(wire["error"]["code"], "OPERATION_INTERRUPTED");
    }
}
