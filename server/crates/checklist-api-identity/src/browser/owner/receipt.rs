use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use checklist_domain::browser_write::{BrowserAction, ProofKind};
use checklist_store_admission::{Receipt, ReceiptBody, ReceiptOutcome, Terminal};
use checklist_store_core::Error;
use serde_json::{Value, json};

pub(super) fn response(
    receipt: Receipt,
    action: BrowserAction,
    project: &str,
) -> Result<Response, Error> {
    let result = match receipt.outcome {
        ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(result))) => result,
        ReceiptOutcome::Terminal(Terminal::Failure { code, .. }) => return Ok(error(&code)),
        _ => return Err(Error::Conflict),
    };
    let result = if action == BrowserAction::MessageSend {
        message(result, project)?
    } else {
        json!({"project_id":project,"request_id":result["id"],"state":result["state"],
               "revision":result["revision"].as_i64().ok_or(Error::Conflict)?.to_string(),
               "owner_snoozed":result["owner_snoozed"]})
    };
    Ok(Json(json!({
        "command_id":receipt.command_id,"status":"succeeded",
        "proof_kind":ProofKind::BrowserAutheliaSession,"result":result
    }))
    .into_response())
}

fn message(result: Value, project: &str) -> Result<Value, Error> {
    let deliveries: Vec<_> = result["deliveries"]
        .as_array()
        .ok_or(Error::Conflict)?
        .iter()
        .map(|delivery| {
            json!({
                "id":delivery["id"],"recipient_session_id":delivery["recipient_session_id"],
                "state":delivery["state"]
            })
        })
        .collect();
    Ok(json!({"project_id":project,"message_id":result["id"],
              "delivery_status":result["delivery_status"],"deliveries":deliveries}))
}

fn error(code: &str) -> Response {
    let status = match code {
        "INVALID_INPUT" | "REVISION_REQUIRED" => StatusCode::BAD_REQUEST,
        "FORBIDDEN" | "HUMAN_CHANNEL_REQUIRED" | "POLICY_DENIED" => StatusCode::FORBIDDEN,
        "NOT_FOUND" => StatusCode::NOT_FOUND,
        "RESULT_TOO_LARGE" => StatusCode::PAYLOAD_TOO_LARGE,
        "REQUEST_CHANGED" | "REVISION_CONFLICT" | "RECIPIENT_CHANGED" => StatusCode::CONFLICT,
        _ => StatusCode::UNPROCESSABLE_ENTITY,
    };
    (status, Json(json!({"error":{"code":code,"details":{}}}))).into_response()
}
