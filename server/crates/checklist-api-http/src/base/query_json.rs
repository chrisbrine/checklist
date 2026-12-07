use super::{
    ReserveOutput,
    limits::{ORDINARY_FRAME_BYTES, TRANSIENT_BYTES, decoded_json_charge},
};
use crate::identity::StrictJson;
use axum::{
    extract::Query,
    http::{Extensions, Uri},
};
use checklist_domain::media_authoring::{canonical_query_filter, decode_query_filter};
use checklist_store_core::Error;
use checklist_store_projects::ReadError;
use serde_json::{Map, Value, json};
use std::sync::{Arc, LazyLock};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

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

    fn reserve(&self, bytes: usize) -> Result<OwnedSemaphorePermit, ReadError> {
        match self.extensions.get::<QueryReserve>() {
            Some(reserve) => (reserve.0)(self.extensions, bytes),
            None => u32::try_from(bytes)
                .ok()
                .and_then(|size| STANDALONE.clone().try_acquire_many_owned(size).ok()),
        }
        .ok_or_else(|| ReadError::Rule("PROJECTION_BUSY", json!({})))
    }

    pub fn decode(&mut self, bytes: &[u8]) -> Result<Value, ReadError> {
        let charge =
            decoded_json_charge(bytes, ORDINARY_FRAME_BYTES).map_err(|_| Error::InvalidInput)?;
        let permit = self.reserve(charge)?;
        let StrictJson(value) = serde_json::from_slice(bytes).map_err(|_| Error::InvalidInput)?;
        self.permits.push(permit);
        Ok(value)
    }

    pub fn compound(&mut self, wire: &str) -> Result<Map<String, Value>, ReadError> {
        let _wire = self.reserve(wire.len())?;
        let bytes = decode_query_filter(wire).ok_or(Error::InvalidInput)?;
        let value = self.decode(&bytes)?;
        if canonical_query_filter(&value).as_deref() != Some(bytes.as_slice()) {
            return Err(Error::InvalidInput.into());
        }
        let Value::Object(fields) = value else {
            return Err(Error::InvalidInput.into());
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

#[cfg(test)]
mod tests {
    use super::*;
    use checklist_domain::identity::encode_secret;

    fn arena(capacity: usize) -> (Extensions, Arc<Semaphore>) {
        let semaphore = Arc::new(Semaphore::new(capacity));
        let mut ext = Extensions::new();
        ext.insert(semaphore.clone());
        ext.insert(QueryReserve(|ext, bytes| {
            ext.get::<Arc<Semaphore>>()?
                .clone()
                .try_acquire_many_owned(bytes.try_into().ok()?)
                .ok()
        }));
        (ext, semaphore)
    }

    #[test]
    fn query_arena_reserves_before_parse_and_releases_invalid_json() {
        let bytes = br#"{"field":}"#;
        let charge = decoded_json_charge(bytes, ORDINARY_FRAME_BYTES).unwrap();
        let (ext, _) = arena(charge - 1);
        assert!(matches!(
            QueryJson::new(&ext).decode(bytes),
            Err(ReadError::Rule("PROJECTION_BUSY", _))
        ));
        let (ext, ledger) = arena(charge);
        assert!(QueryJson::new(&ext).decode(bytes).is_err());
        assert_eq!(ledger.available_permits(), charge);
    }

    #[test]
    fn query_arena_holds_every_field_until_the_query_drops() {
        let raw = br#"{"examples":{}}"#;
        let wire = encode_secret(raw);
        let charge = decoded_json_charge(raw, ORDINARY_FRAME_BYTES).unwrap();
        let capacity = 2 * charge + wire.len();
        let (ext, ledger) = arena(capacity);
        let mut decoder = QueryJson::new(&ext);
        decoder.compound(&wire).unwrap();
        assert_eq!(ledger.available_permits(), capacity - charge);
        decoder.decode(raw).unwrap();
        assert_eq!(ledger.available_permits(), wire.len());
        assert!(matches!(
            decoder.decode(raw),
            Err(ReadError::Rule("PROJECTION_BUSY", _))
        ));
        drop(decoder);
        assert_eq!(ledger.available_permits(), capacity);
    }

    #[tokio::test]
    async fn query_arena_releases_when_the_handler_is_cancelled() {
        let (ext, ledger) = arena(4096);
        let (send, ready) = tokio::sync::oneshot::channel();
        let request = tokio::spawn(wait_with_query(ext, send));
        ready.await.unwrap();
        assert!(ledger.available_permits() < 4096);
        request.abort();
        assert!(request.await.unwrap_err().is_cancelled());
        assert_eq!(ledger.available_permits(), 4096);
    }

    async fn wait_with_query(ext: Extensions, ready: tokio::sync::oneshot::Sender<()>) {
        let mut decoder = QueryJson::new(&ext);
        let _args = decoder.decode(br#"{"filter":{}}"#).unwrap();
        ready.send(()).unwrap();
        std::future::pending::<()>().await;
    }
}
