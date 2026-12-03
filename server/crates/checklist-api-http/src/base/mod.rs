//! Limits and framing shared by Checklist transports.

pub mod limits;

use axum::{
    Json,
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::{
    Deserialize, Deserializer,
    de::{Error, MapAccess, SeqAccess, Visitor},
};
use serde_json::{Value, json};
use std::fmt;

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

/// Deserializes one complete JSON value without building a value tree.
pub struct JsonSyntax;

impl<'de> Deserialize<'de> for JsonSyntax {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // The ordinary string decoder checks Unicode escapes and surrogate pairs.
        deserializer.deserialize_any(SyntaxVisitor)
    }
}
struct SyntaxVisitor;

impl<'de> Visitor<'de> for SyntaxVisitor {
    type Value = JsonSyntax;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a JSON value")
    }

    fn visit_unit<E: Error>(self) -> Result<Self::Value, E> {
        Ok(JsonSyntax)
    }

    fn visit_bool<E: Error>(self, _: bool) -> Result<Self::Value, E> {
        Ok(JsonSyntax)
    }

    fn visit_i64<E: Error>(self, _: i64) -> Result<Self::Value, E> {
        Ok(JsonSyntax)
    }

    fn visit_u64<E: Error>(self, _: u64) -> Result<Self::Value, E> {
        Ok(JsonSyntax)
    }

    fn visit_f64<E: Error>(self, _: f64) -> Result<Self::Value, E> {
        Ok(JsonSyntax)
    }

    fn visit_str<E: Error>(self, _: &str) -> Result<Self::Value, E> {
        Ok(JsonSyntax)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        while seq.next_element::<JsonSyntax>()?.is_some() {}
        Ok(JsonSyntax)
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        while map.next_entry::<JsonSyntax, JsonSyntax>()?.is_some() {}
        Ok(JsonSyntax)
    }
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
