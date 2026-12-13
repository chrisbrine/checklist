//! Limits and framing shared by Checklist transports.

pub mod limits;
pub mod mcp;
pub mod receipt;
pub mod stream;
pub mod target;

use axum::{
    Json,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};
use std::marker::PhantomData;

pub type ReserveOutput =
    fn(&axum::http::Extensions, usize) -> Option<tokio::sync::OwnedSemaphorePermit>;

#[derive(Clone, Copy)]
pub struct BoundedRawOutput;

/// Revalidate a representation from a currently authorized read.
pub fn conditional_read(
    headers: &HeaderMap,
    etag: &str,
    cacheable: bool,
    send: impl FnOnce() -> Response,
) -> Response {
    let matches = cacheable
        && headers.get_all(header::IF_NONE_MATCH).iter().any(|field| {
            field.to_str().is_ok_and(|tags| {
                tags.split(',')
                    .map(str::trim)
                    .any(|tag| tag.strip_prefix("W/").unwrap_or(tag) == etag)
            })
        });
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

pub fn unavailable_receipt(command_id: &str) -> Value {
    json!({"command_id":command_id,"error":{"code":"RECEIPT_UNAVAILABLE","details":{}}})
}

/// A fixed-size refusal that can be sent even when the projection budget is full.
pub fn receipt_unavailable_response(id: &str) -> Response {
    bounded_refusal(unavailable_receipt(id))
}

/// The bounded refusal with its reason, sent outside the projection budget.
pub fn explained_receipt_response(id: &str, fault: receipt::ReceiptFault) -> Response {
    bounded_refusal(receipt::explained_receipt(id, fault))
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
