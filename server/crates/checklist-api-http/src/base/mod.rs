pub(crate) mod command_http;
pub use checklist_api_base::target;
use serde_json::json;

use axum::response::Response;
pub use checklist_api_base::{
    BoundedRawOutput, JsonSyntax, QueryError, QueryJson, QueryReserve, ReserveOutput,
    apply_item_filter, explained_receipt_response, framing, headers, http_reply, limits, mcp,
    projected_receipt_response, receipt, receipt_refusal_response, stream,
};
use checklist_store_core::{AuthError, Error};
use checklist_store_projects::ReadError;
use receipt::ReceiptKind;

pub(crate) fn query_read_error(error: QueryError) -> ReadError {
    match error {
        QueryError::InvalidInput => Error::InvalidInput.into(),
        QueryError::Busy => ReadError::Rule("PROJECTION_BUSY", json!({})),
    }
}

/// The explained refusal for a receipt the store could not read.
pub fn store_receipt_response(id: &str, cause: &Error, kind: ReceiptKind) -> Response {
    checklist_api_base::store_receipt_response(id, (cause.code(), cause.sqlstate()), kind)
}

/// The explained refusal when `error` is a receipt the store could not read.
pub fn auth_receipt_response(error: &AuthError, kind: ReceiptKind) -> Option<Response> {
    let AuthError::Store(Error::ReceiptUnavailable { command_id, cause }) = error else {
        return None;
    };
    Some(store_receipt_response(command_id, cause, kind))
}

#[cfg(test)]
use serde_json::Value;
#[cfg(test)]
pub(crate) mod receipt_tests;

#[cfg(test)]
mod media_http_tests {
    use axum::http::StatusCode;
    use checklist_api_base::headers::rule_status_code;

    #[test]
    fn media_status_covers_auth_encoding_payload_and_outage_codes() {
        for (code, expected) in [
            ("UNAUTHENTICATED", StatusCode::UNAUTHORIZED),
            ("PROJECTION_BUSY", StatusCode::TOO_MANY_REQUESTS),
            ("PAYLOAD_TOO_LARGE", StatusCode::PAYLOAD_TOO_LARGE),
            ("CAPACITY_EXCEEDED", StatusCode::PAYLOAD_TOO_LARGE),
            ("UNSUPPORTED_ENCODING", StatusCode::UNSUPPORTED_MEDIA_TYPE),
            ("POLICY_DENIED", StatusCode::FORBIDDEN),
            ("ORIGINAL_CLEANED", StatusCode::GONE),
            ("OBJECT_STORE_UNAVAILABLE", StatusCode::SERVICE_UNAVAILABLE),
        ] {
            assert_eq!(rule_status_code(code), expected, "{code}");
        }
    }
}
