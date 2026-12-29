use serde::{Deserialize, Deserializer};
use serde_json::Value;
use std::io;
use uuid::Uuid;

/// Selects an app thread from host-authored metadata on a verified channel.
#[derive(Clone, Copy, Debug, Deserialize)]
pub struct CallMetadata {
    #[serde(rename = "threadId", default, deserialize_with = "uuid")]
    pub thread: Option<Uuid>,
}

fn parse_canonical_uuid(raw: &str) -> Option<Uuid> {
    Uuid::parse_str(raw)
        .ok()
        .filter(|id| !id.is_nil() && id.to_string() == raw)
}

fn uuid<'de, D: Deserializer<'de>>(decoder: D) -> Result<Option<Uuid>, D::Error> {
    let raw = String::deserialize(decoder)?;
    parse_canonical_uuid(&raw)
        .map(Some)
        .ok_or_else(|| serde::de::Error::custom("invalid host thread ID"))
}

#[derive(Deserialize)]
struct Request {
    params: Option<Params>,
}

#[derive(Deserialize)]
struct Params {
    #[serde(rename = "_meta")]
    metadata: Option<CallMetadata>,
}

/// Read only the RPC metadata. Typed decoding also rejects repeated fields
/// before JSON normalization can discard them.
pub fn host_thread(frame: &[u8]) -> Result<Option<Uuid>, serde_json::Error> {
    let frame: Request = serde_json::from_slice(frame)?;
    Ok(frame.params.and_then(|p| p.metadata).and_then(|m| m.thread))
}

/// Extract host-authored `_meta.threadId` from a parsed JSON request without re-serializing.
pub fn host_thread_value(request: &Value) -> io::Result<Option<Uuid>> {
    let bad = || io::Error::new(io::ErrorKind::InvalidData, "invalid host thread ID");
    let Some(params) = request
        .as_object()
        .ok_or_else(bad)?
        .get("params")
        .filter(|v| !v.is_null())
    else {
        return Ok(None);
    };
    let Some(meta) = params
        .as_object()
        .ok_or_else(bad)?
        .get("_meta")
        .filter(|v| !v.is_null())
    else {
        return Ok(None);
    };
    let Some(raw) = meta.as_object().ok_or_else(bad)?.get("threadId") else {
        return Ok(None);
    };
    raw.as_str()
        .and_then(parse_canonical_uuid)
        .map(Some)
        .ok_or_else(bad)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn codex_thread_metadata_uses_only_one_canonical_host_field() {
        let id = "01912345-1234-7000-8000-123456789abc";
        let host = format!(
            r#"{{"params":{{"_meta":{{"threadId":"{id}","progressToken":1}},"arguments":{{"threadId":"wrong"}}}}}}"#
        );
        let parsed: Value = serde_json::from_str(&host).unwrap();
        assert_eq!(
            host_thread(host.as_bytes()).unwrap(),
            Uuid::parse_str(id).ok()
        );
        assert_eq!(
            host_thread_value(&parsed).unwrap(),
            Uuid::parse_str(id).ok()
        );
        let ignored = br#"{"params":{"arguments":{"_meta":{"threadId":"ignored"}}}}"#;
        assert_eq!(host_thread(ignored).unwrap(), None);
        assert_eq!(
            host_thread_value(&serde_json::from_slice(ignored).unwrap()).unwrap(),
            None
        );
        for metadata in [
            r#"{"threadId":null}"#.to_owned(),
            format!(r#"{{"threadId":"{}"}}"#, id.to_ascii_uppercase()),
            format!(r#"{{"threadId":"{id}","threadId":"{id}"}}"#),
            r#"{"threadId":"00000000-0000-0000-0000-000000000000"}"#.to_owned(),
        ] {
            let frame = format!(r#"{{"params":{{"_meta":{metadata}}}}}"#);
            assert!(host_thread(frame.as_bytes()).is_err());
        }
        for bad in [
            json!(null),
            json!({"params": []}),
            json!({"params": {"_meta": "bad"}}),
            json!({"params": {"_meta": {"threadId": null}}}),
            json!({"params": {"_meta": {"threadId": id.to_ascii_uppercase()}}}),
            json!({"params": {"_meta": {"threadId": "00000000-0000-0000-0000-000000000000"}}}),
        ] {
            assert!(host_thread_value(&bad).is_err(), "{bad}");
        }
        assert_eq!(host_thread_value(&json!({"params": null})).unwrap(), None);
        assert_eq!(
            host_thread_value(&json!({"params": {"_meta": null}})).unwrap(),
            None
        );
    }
}
