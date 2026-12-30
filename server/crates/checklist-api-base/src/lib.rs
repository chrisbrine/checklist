//! Limits and framing shared by Checklist transports.

pub mod communication_input;
pub mod framing;
pub mod headers;
pub mod http_reply;
pub mod limits;
pub mod mcp;
mod query_json;
pub mod read_errors;
pub mod receipt;
pub mod stream;
mod strict_json;
pub mod target;

pub use query_json::{QueryError, QueryJson, QueryReserve, apply_item_filter};
pub use strict_json::StrictJson;

use axum::{
    Json,
    http::{Extensions, HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Deserializer};
use serde_json::Value;
use std::marker::PhantomData;

/// The composition root supplies its bounded response projection for the
/// current request, using the ordinary 2A frame budget.
pub type ProjectResponse = fn(&Extensions, &Value) -> Response;

pub type ReserveOutput =
    fn(&axum::http::Extensions, usize) -> Option<tokio::sync::OwnedSemaphorePermit>;

#[derive(Clone, Copy)]
pub struct BoundedRawOutput;

pub fn cursor_bearing(data: &Value) -> bool {
    data.as_object()
        .into_iter()
        .flatten()
        .any(|(key, value)| (key == "cursor" || key.ends_with("_cursor")) && value.is_string())
}

/// True when any comma-separated tag in a single `If-None-Match` value matches `etag`
/// (rejecting wildcard `*` because a scoped validator is required).
pub fn tags_match(header_value: &str, etag: &str) -> bool {
    !etag.is_empty()
        && etag != "*"
        && header_value
            .split(',')
            .map(str::trim)
            .any(|tag| tag != "*" && tag.strip_prefix("W/").unwrap_or(tag) == etag)
}

/// True when any `If-None-Match` header matches `etag` (rejecting wildcard `*`).
pub fn if_none_match_matches(headers: &HeaderMap, etag: &str) -> bool {
    !etag.is_empty()
        && etag != "*"
        && headers
            .get_all(header::IF_NONE_MATCH)
            .iter()
            .any(|field| field.to_str().is_ok_and(|tags| tags_match(tags, etag)))
}

/// Revalidate a representation from a currently authorized read.
pub fn conditional_read(
    headers: &HeaderMap,
    etag: &str,
    cacheable: bool,
    send: impl FnOnce() -> Response,
) -> Response {
    let matches = cacheable && if_none_match_matches(headers, etag);
    let mut response = if matches {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        send()
    };
    if response.status().is_success() || matches {
        if let Ok(etag) = HeaderValue::from_str(etag) {
            response.headers_mut().insert(header::ETAG, etag);
        }
        let control = if cacheable {
            "private, no-cache"
        } else {
            "no-store"
        };
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static(control));
    }
    response
}

/// The bounded refusal with its reason, sent outside the projection budget.
pub fn explained_receipt_response(
    id: &str,
    fault: receipt::ReceiptFault,
    kind: receipt::ReceiptKind,
) -> Response {
    bounded_refusal(receipt::explained_receipt(id, fault, kind))
}

/// The bounded refusal for a reply that its output projection refused.
pub fn projected_receipt_response(
    id: &str,
    status: StatusCode,
    kind: receipt::ReceiptKind,
) -> Response {
    explained_receipt_response(id, receipt::ReceiptFault::from_status(status), kind)
}

/// The bounded refusal for a receipt the store could not read, classified by
/// the store cause's code and SQLSTATE.
pub fn store_receipt_response(
    id: &str,
    (code, sqlstate): (&str, Option<&str>),
    kind: receipt::ReceiptKind,
) -> Response {
    explained_receipt_response(id, receipt::ReceiptFault::from_cause(code, sqlstate), kind)
}

/// The bounded refusal with details that already carry their explanation.
pub fn receipt_refusal_response(id: &str, details: Value) -> Response {
    bounded_refusal(receipt::receipt_refusal(id, details))
}

fn bounded_refusal(refusal: Value) -> Response {
    let mut response = (StatusCode::CONFLICT, Json(refusal)).into_response();
    response.extensions_mut().insert(BoundedRawOutput);
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// Admits a JSON value using the transport caller's syntax decoder.
pub struct JsonSyntax<T>(PhantomData<T>);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for JsonSyntax<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        T::deserialize(deserializer)?;
        Ok(Self(PhantomData))
    }
}
