pub use checklist_api_base::target;
use serde_json::{Value, json};

use axum::response::Response;
pub use checklist_api_base::{
    BoundedRawOutput, JsonSyntax, QueryError, QueryJson, QueryReserve, ReserveOutput,
    apply_item_filter, explained_receipt_response, framing, headers, limits, mcp,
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

/// The explained refusal for a media receipt the store could not read.
pub fn media_receipt_response(id: &str, cause: &Error) -> Response {
    store_receipt_response(id, cause, ReceiptKind::Media)
}

/// The explained refusal when `error` is a receipt the store could not read.
pub fn auth_receipt_response(error: &AuthError, kind: ReceiptKind) -> Option<Response> {
    let AuthError::Store(Error::ReceiptUnavailable { command_id, cause }) = error else {
        return None;
    };
    Some(store_receipt_response(command_id, cause, kind))
}

pub(crate) fn apply_media_revision(
    headers: &axum::http::HeaderMap,
    args: &mut serde_json::Map<String, Value>,
) -> Result<(), checklist_store_core::Error> {
    use crate::identity::field;
    use checklist_store_core::Error;
    if let Some(tag) = field(headers, "if-match")? {
        let revision = tag
            .strip_prefix('"')
            .and_then(|tag| tag.strip_suffix('"'))
            .and_then(|tag| tag.split_once('-'))
            .filter(|(_, digest)| {
                digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit())
            })
            .and_then(|(revision, _)| revision.parse::<i64>().ok())
            .filter(|rev| *rev > 0)
            .ok_or(Error::InvalidInput)?;
        if args.contains_key("if_match")
            || args
                .get("expected_revision")
                .is_some_and(|val| val.as_i64() != Some(revision))
        {
            return Err(Error::InvalidInput);
        }
        args.insert("expected_revision".into(), json!(revision));
        args.insert("if_match".into(), json!(tag));
    } else if args.contains_key("if_match") {
        return Err(Error::InvalidInput);
    }
    Ok(())
}

pub(crate) fn media_bearer(headers: &axum::http::HeaderMap) -> Result<&str, AuthError> {
    crate::identity::field(headers, "authorization")?
        .and_then(|header| checklist_api_base::headers::parse_bearer_token(header, 256))
        .ok_or(AuthError::Unauthenticated)
}

pub(crate) fn media_status(code: &str) -> axum::http::StatusCode {
    use axum::http::StatusCode;
    match code {
        "PROJECTION_BUSY" => StatusCode::TOO_MANY_REQUESTS,
        "INVALID_INPUT" => StatusCode::BAD_REQUEST,
        "UNAUTHENTICATED" => StatusCode::UNAUTHORIZED,
        "FORBIDDEN"
        | "HUMAN_CHANNEL_REQUIRED"
        | "OWNER_PROOF_REFUSED"
        | "POLICY_DENIED"
        | "CAPABILITY_FORBIDDEN" => StatusCode::FORBIDDEN,
        "NOT_FOUND" => StatusCode::NOT_FOUND,
        "COMMAND_RESULT_EXPIRED" | "ORIGINAL_CLEANED" => StatusCode::GONE,
        "REVISION_CONFLICT" => StatusCode::PRECONDITION_FAILED,
        "REVISION_REQUIRED" => StatusCode::PRECONDITION_REQUIRED,
        "PAYLOAD_TOO_LARGE" | "RESULT_TOO_LARGE" | "CAPACITY_EXCEEDED" => {
            StatusCode::PAYLOAD_TOO_LARGE
        }
        "UNSUPPORTED_ENCODING" => StatusCode::UNSUPPORTED_MEDIA_TYPE,
        "STORE_UNAVAILABLE"
        | "STORE_FENCED"
        | "STORE_CONTINUITY_UNPROVED"
        | "OBJECT_STORE_UNAVAILABLE" => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::CONFLICT,
    }
}

#[cfg(test)]
pub(crate) mod receipt_tests;

#[cfg(test)]
mod media_http_tests {
    use super::{media_bearer, media_status};
    use axum::http::{HeaderMap, HeaderValue, StatusCode};

    #[test]
    fn media_bearer_accepts_case_insensitive_scheme_and_rejects_bad_tokens() {
        let mut h = HeaderMap::new();
        let long_ok = format!("bearer {}", "a".repeat(256));
        h.insert("authorization", HeaderValue::from_str(&long_ok).unwrap());
        assert_eq!(media_bearer(&h).unwrap().len(), 256);

        for bad in [
            "Bearer ",
            "Bearer tok with space",
            "Basic abc",
            &format!("Bearer {}", "a".repeat(257)),
        ] {
            h.insert("authorization", HeaderValue::from_str(bad).unwrap());
            assert!(media_bearer(&h).is_err(), "{bad}");
        }
    }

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
            assert_eq!(media_status(code), expected, "{code}");
        }
    }
}
