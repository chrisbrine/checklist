//! Typed Codex rollout records used by the workspace proof.

use super::{HEADER, Refusal, UNPROVEN};
use serde::{
    Deserialize, Deserializer,
    de::{IgnoredAny, MapAccess, SeqAccess, Visitor},
};
use std::{
    borrow::Cow,
    fmt,
    fs::File,
    io::{BufRead, BufReader, Read},
};
use uuid::Uuid;

#[derive(Deserialize)]
struct SessionMetaRecord<'a> {
    #[serde(rename = "type", borrow)]
    kind: Cow<'a, str>,
    payload: SessionMeta,
}

#[derive(Deserialize)]
pub(super) struct SessionMeta {
    pub(super) id: Uuid,
    pub(super) cwd: String,
}

pub(super) fn header(file: &File, is_target: bool) -> Result<Option<SessionMeta>, Refusal> {
    let mut line = Vec::new();
    BufReader::new(file.take(HEADER))
        .read_until(b'\n', &mut line)
        .map_err(|_| UNPROVEN)?;
    if !line.ends_with(b"\n") {
        return if is_target { Err(UNPROVEN) } else { Ok(None) };
    }
    let record: SessionMetaRecord<'_> = serde_json::from_slice(&line).map_err(|_| UNPROVEN)?;
    if record.kind != "session_meta" {
        return Err(UNPROVEN);
    }
    Ok(Some(record.payload))
}

#[derive(Deserialize)]
struct TurnRecord<'a> {
    #[serde(rename = "type", borrow)]
    kind: Cow<'a, str>,
    #[serde(default)]
    payload: Option<TurnPayload>,
}

enum TurnPayload {
    Valid(String),
    Other,
}

impl<'de> Deserialize<'de> for TurnPayload {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(TurnPayloadVisitor)
    }
}

fn visit_payload_entry<'de, A: MapAccess<'de>>(
    map: &mut A,
    key: &str,
    cwd: &mut Option<String>,
    invalid: &mut bool,
) -> Result<(), A::Error> {
    if key != "cwd" {
        let _ = map.next_value::<IgnoredAny>()?;
        return Ok(());
    }
    if cwd.is_some() {
        *invalid = true;
        let _ = map.next_value::<IgnoredAny>()?;
        return Ok(());
    }
    match map.next_value::<serde_json::Value>()? {
        serde_json::Value::String(s) => *cwd = Some(s),
        _ => *invalid = true,
    }
    Ok(())
}

struct TurnPayloadVisitor;

impl<'de> Visitor<'de> for TurnPayloadVisitor {
    type Value = TurnPayload;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a rollout payload")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut cwd: Option<String> = None;
        let mut invalid = false;
        while let Some(key) = map.next_key::<Cow<'de, str>>()? {
            visit_payload_entry(&mut map, &key, &mut cwd, &mut invalid)?;
        }
        Ok(match cwd {
            Some(cwd) if !invalid => TurnPayload::Valid(cwd),
            _ => TurnPayload::Other,
        })
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(TurnPayload::Other)
    }

    fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
        Ok(TurnPayload::Other)
    }

    fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
        Ok(TurnPayload::Other)
    }

    fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
        Ok(TurnPayload::Other)
    }

    fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
        Ok(TurnPayload::Other)
    }

    fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
        Ok(TurnPayload::Other)
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(TurnPayload::Other)
    }
}

/// Parse one rollout line in a single JSON pass: returns `Ok(Some(cwd))` for a valid
/// `turn_context`, `Ok(None)` for any other valid record type, or `Err(UNPROVEN)`.
pub(super) fn parse_turn_cwd(line: &[u8]) -> Result<Option<String>, Refusal> {
    let record: TurnRecord<'_> = serde_json::from_slice(line).map_err(|_| UNPROVEN)?;
    if record.kind != "turn_context" {
        return Ok(None);
    }
    match record.payload {
        Some(TurnPayload::Valid(cwd)) => Ok(Some(cwd)),
        _ => Err(UNPROVEN),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_turn_cwd_handles_escaped_json_keys_in_turn_and_non_turn_lines() {
        let turn_escaped_other = br#"{"type":"turn_context","payload":{"a\"b":1,"c\\d":"x","e\nf":true,"g\u0041h":[],"cwd":"/ws/alpha"}}"#;
        assert_eq!(
            parse_turn_cwd(turn_escaped_other),
            Ok(Some("/ws/alpha".to_owned()))
        );

        let turn_escaped_cwd = br#"{"type":"turn_context","payload":{"c\u0077d":"/ws/beta"}}"#;
        assert_eq!(
            parse_turn_cwd(turn_escaped_cwd),
            Ok(Some("/ws/beta".to_owned()))
        );

        let non_turn_response = br#"{"type":"response_item","payload":{"k\"quote":"mentions turn_context","k\\slash":1,"k\nline":"turn_context","k\u0041":2}}"#;
        assert_eq!(parse_turn_cwd(non_turn_response), Ok(None));

        let non_turn_event =
            br#"{"type":"event_msg","payload":{"nested\"key":{"msg":"turn_context"}}}"#;
        assert_eq!(parse_turn_cwd(non_turn_event), Ok(None));

        let dup_cwd = br#"{"type":"turn_context","payload":{"cwd":"/ws/a","c\u0077d":"/ws/b"}}"#;
        assert_eq!(parse_turn_cwd(dup_cwd), Err(Refusal::Unproven));
    }
}
