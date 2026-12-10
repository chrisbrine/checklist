use crate::{
    Error,
    mcp::{tool_error, unknown_outcome},
};
use reqwest::StatusCode;
use serde_json::{Value, json};
use std::io;
use uuid::Uuid;

pub const RESTART_REQUIRED: &str = "SOURCE_CAPTURE_RESTART_REQUIRED";

pub enum CaptureFailure {
    Refused(String),
    ReservationReceiptUnavailable(Uuid, Value),
    PutRefused(&'static str, StatusCode),
    InFlight(Uuid),
    Upstream(Error),
}

impl From<Error> for CaptureFailure {
    fn from(error: Error) -> Self {
        Self::Upstream(error)
    }
}

pub fn refusal(code: &str) -> CaptureFailure {
    CaptureFailure::Refused(code.into())
}

pub fn failure_reply(id: Value, failure: CaptureFailure) -> Value {
    match failure {
        CaptureFailure::ReservationReceiptUnavailable(reservation, receipt) => {
            crate::mcp::tool_error_details(
                id,
                "RECEIPT_UNAVAILABLE",
                &format!("The upload reservation receipt is unavailable for {reservation}."),
                json!({"reservation_receipt":receipt}),
                None,
            )
        }
        CaptureFailure::Refused(code) => {
            let message = match code.as_str() {
                "ICON_DIMENSIONS" => "Choose an image with 1 to 4,096 pixels per edge.",
                "ICON_ANIMATED" => "Choose a still image.",
                "ICON_FORMAT_UNSUPPORTED" => "Choose a PNG, JPEG or WebP image.",
                "ICON_INVALID_IMAGE" => "The image is incomplete or cannot be decoded.",
                RESTART_REQUIRED => {
                    "The server refused the source proof. Run a fresh capture without the old command ID."
                }
                _ => &code,
            };
            tool_error(id, &code, message, None)
        }
        CaptureFailure::PutRefused(code, status) => {
            let status = status.as_u16();
            let message = format!("{code}. The object transfer returned HTTP {status}.");
            let mut reply = tool_error(id, code, &message, None);
            reply["result"]["structuredContent"]["error"]["http_status"] = json!(status);
            reply
        }
        CaptureFailure::InFlight(command) => tool_error(
            id,
            crate::transfer_commit::IN_FLIGHT,
            "The object transfer is still active. Replay this command ID with the original source selection.",
            Some(command),
        ),
        CaptureFailure::Upstream(Error::Unknown(command)) => unknown_outcome(id, command),
        CaptureFailure::Upstream(Error::Http(StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN)) => {
            tool_error(id, "NOT_AUTHORIZED", "NOT_AUTHORIZED", None)
        }
        CaptureFailure::Upstream(_) => {
            tool_error(id, "CHECKLIST_UNAVAILABLE", "CHECKLIST_UNAVAILABLE", None)
        }
    }
}

pub fn stage_failure(error: io::Error) -> CaptureFailure {
    let code = error.to_string();
    refusal(if short_code(&code) {
        &code
    } else {
        "SOURCE_CAPTURE_FAILED"
    })
}

pub fn receipt_failure(reply: &Value, fallback: &str) -> CaptureFailure {
    let code = reply["error"]["code"]
        .as_str()
        .filter(|code| !code.is_empty() && short_code(code));
    refusal(code.unwrap_or(fallback))
}

fn short_code(code: &str) -> bool {
    let valid = |byte: u8| byte.is_ascii_uppercase() || byte == b'_';
    code.len() <= 64 && code.bytes().all(valid)
}
