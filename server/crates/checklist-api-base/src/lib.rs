//! Limits and framing shared by Checklist transports.

pub mod limits;

use axum::{
    Json,
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};
use std::marker::PhantomData;

pub type ReserveOutput =
    fn(&axum::http::Extensions, usize) -> Option<tokio::sync::OwnedSemaphorePermit>;

#[derive(Clone, Copy)]
pub struct BoundedRawOutput;

pub fn unavailable_receipt(command_id: &str) -> Value {
    json!({"command_id":command_id,"error":{"code":"RECEIPT_UNAVAILABLE","details":{}}})
}

/// A fixed-size refusal that can be sent even when the projection budget is full.
pub fn receipt_unavailable_response(id: &str) -> Response {
    let mut response = (StatusCode::CONFLICT, Json(unavailable_receipt(id))).into_response();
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
