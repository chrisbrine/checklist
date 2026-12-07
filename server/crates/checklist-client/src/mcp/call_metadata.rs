use serde::{Deserialize, Deserializer};
use uuid::Uuid;

/// Selects an app thread from host-authored metadata on a verified channel.
#[derive(Clone, Copy, Debug, Deserialize)]
pub(crate) struct CallMetadata {
    #[serde(rename = "threadId", default, deserialize_with = "uuid")]
    pub(crate) thread: Option<Uuid>,
}

fn uuid<'de, D: Deserializer<'de>>(decoder: D) -> Result<Option<Uuid>, D::Error> {
    let raw = String::deserialize(decoder)?;
    Uuid::parse_str(&raw)
        .ok()
        .filter(|id| !id.is_nil() && id.to_string() == raw)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_thread_metadata_uses_only_one_canonical_host_field() {
        let id = "01912345-1234-7000-8000-123456789abc";
        let host = format!(
            r#"{{"params":{{"_meta":{{"threadId":"{id}","progressToken":1}},"arguments":{{"threadId":"wrong"}}}}}}"#
        );
        assert_eq!(
            host_thread(host.as_bytes()).unwrap(),
            Uuid::parse_str(id).ok()
        );
        assert_eq!(
            host_thread(br#"{"params":{"arguments":{"_meta":{"threadId":"ignored"}}}}"#).unwrap(),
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
    }
}
