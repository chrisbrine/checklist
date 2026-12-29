pub use checklist_api_base::target;
use serde_json::{Value, json};

mod query_json;
pub use query_json::{QueryJson, QueryReserve};
mod named_query;
pub use named_query::{matches_query_field, named_query};

use axum::response::Response;
pub use checklist_api_base::{
    BoundedRawOutput, JsonSyntax, ReserveOutput, explained_receipt_response, framing, limits, mcp,
    projected_receipt_response, receipt, receipt_refusal_response, stream,
};
use checklist_store_core::{AuthError, Error};
use receipt::ReceiptKind;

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

#[cfg(test)]
pub(crate) mod receipt_tests;
