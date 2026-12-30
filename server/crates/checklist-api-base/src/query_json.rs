use crate::{
    ReserveOutput, StrictJson,
    limits::{QUERY_JSON_CHARGE, TRANSIENT_BYTES, decoded_json_charge},
};
use axum::{
    extract::Query,
    http::{Extensions, Uri},
};
use checklist_domain::media_authoring::{canonical_query_filter, decode_query_filter};
use checklist_store_core::Error;
use serde_json::{Map, Value};
use std::sync::{Arc, LazyLock};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// Refusal returned by bounded query decoding before transport error framing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueryError {
    InvalidInput,
    Busy,
}

impl From<Error> for QueryError {
    fn from(_: Error) -> Self {
        Self::InvalidInput
    }
}

/// The composed API supplies its ingress arena. Standalone router fragments
/// share a bounded arena when mounted without the server ingress.
#[derive(Clone, Copy)]
pub struct QueryReserve(pub ReserveOutput);

static STANDALONE: LazyLock<Arc<Semaphore>> =
    LazyLock::new(|| Arc::new(Semaphore::new(TRANSIENT_BYTES)));

pub struct QueryJson<'a> {
    extensions: &'a Extensions,
    permits: Vec<OwnedSemaphorePermit>,
}

impl<'a> QueryJson<'a> {
    pub fn new(extensions: &'a Extensions) -> Self {
        Self {
            extensions,
            permits: Vec::new(),
        }
    }

    fn reserve(&self, bytes: usize) -> Result<OwnedSemaphorePermit, QueryError> {
        match self.extensions.get::<QueryReserve>() {
            Some(reserve) => (reserve.0)(self.extensions, bytes),
            None => u32::try_from(bytes)
                .ok()
                .and_then(|size| STANDALONE.clone().try_acquire_many_owned(size).ok()),
        }
        .ok_or(QueryError::Busy)
    }

    pub fn decode(&mut self, bytes: &[u8]) -> Result<Value, QueryError> {
        let charge =
            decoded_json_charge(bytes, QUERY_JSON_CHARGE).map_err(|_| QueryError::InvalidInput)?;
        let permit = self.reserve(charge)?;
        let StrictJson(value) =
            serde_json::from_slice(bytes).map_err(|_| QueryError::InvalidInput)?;
        self.permits.push(permit);
        Ok(value)
    }

    pub fn compound(&mut self, wire: &str) -> Result<Map<String, Value>, QueryError> {
        let _wire = self.reserve(wire.len())?;
        let bytes = decode_query_filter(wire).ok_or(QueryError::InvalidInput)?;
        let value = self.decode(&bytes)?;
        if canonical_query_filter(&value).as_deref() != Some(bytes.as_slice()) {
            return Err(QueryError::InvalidInput);
        }
        let Value::Object(fields) = value else {
            return Err(QueryError::InvalidInput);
        };
        Ok(fields)
    }

    pub fn pairs(uri: &Uri, literal_plus: bool) -> Result<Vec<(String, String)>, Error> {
        let escaped;
        let query = uri.query().unwrap_or("");
        let uri = if literal_plus && query.contains('+') {
            escaped = format!("/?{}", query.replace('+', "%2B"))
                .parse()
                .map_err(|_| Error::InvalidInput)?;
            &escaped
        } else {
            uri
        };
        Query::try_from_uri(uri)
            .map(|Query(pairs)| pairs)
            .map_err(|_| Error::InvalidInput)
    }
}

/// Normalize the item-list filter shared by the direct and named GET handlers.
pub fn apply_item_filter(args: &mut Map<String, Value>) -> Result<(), Error> {
    if let Some(Value::Object(filter)) = args.get_mut("filter")
        && let Some(list) = filter.remove("list")
    {
        if !list.is_object() {
            return Err(Error::InvalidInput);
        }
        if filter.is_empty() {
            args.remove("filter");
        }
        args.insert("list".into(), list);
    }
    Ok(())
}

#[cfg(test)]
#[path = "query_json_tests.rs"]
mod tests;
