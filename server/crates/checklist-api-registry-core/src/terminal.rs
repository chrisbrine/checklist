use axum::http::StatusCode;
use checklist_api::base::receipt::{ReceiptFault, ReceiptKind, explained_receipt};
use checklist_store_admission::{ReceiptBody, Terminal};
use serde_json::{Value, json};

pub(crate) fn wire_terminal(id: &str, terminal: Terminal) -> (StatusCode, Value) {
    match terminal {
        Terminal::Success(ReceiptBody::Inline(data)) => (
            StatusCode::OK,
            json!({"data":data,"command_id":id,"command_outcome":"succeeded"}),
        ),
        Terminal::Failure { code, body } => {
            let details = if let Some(ReceiptBody::Inline(data)) = body {
                data
            } else {
                json!({})
            };
            let status = match code.as_str() {
                "INVALID_INPUT" => StatusCode::BAD_REQUEST,
                "FORBIDDEN" | "HUMAN_CHANNEL_REQUIRED" | "POLICY_DENIED" => StatusCode::FORBIDDEN,
                "NOT_FOUND" => StatusCode::NOT_FOUND,
                "REVISION_REQUIRED" => StatusCode::PRECONDITION_REQUIRED,
                "REVISION_CONFLICT" => StatusCode::PRECONDITION_FAILED,
                "COMMAND_RESULT_EXPIRED" => StatusCode::GONE,
                "RESULT_TOO_LARGE" => StatusCode::PAYLOAD_TOO_LARGE,
                _ => StatusCode::CONFLICT,
            };
            let outcome = if code == "BATCH_REVIEW_RETRY" {
                "not_committed"
            } else {
                "rejected"
            };
            (
                status,
                json!({"error":{"code":code,"details":details},"command_id":id,"command_outcome":outcome}),
            )
        }
        Terminal::Success(ReceiptBody::Payload(_)) => {
            // Only hydrated receipt reads carry a stored payload body.
            let reply = explained_receipt(id, ReceiptFault::ProjectionFailed, ReceiptKind::Command);
            (StatusCode::CONFLICT, reply)
        }
    }
}
