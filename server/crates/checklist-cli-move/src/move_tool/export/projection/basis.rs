use super::super::{Result, refusal};
use super::{Fields, media_record_shape, media_scalar_field, redaction::contains_swift_capability};
use serde_json::Value;

pub(in super::super) fn verify_immutable_bases(value: &Value) -> Result<()> {
    verify_bases(value, Fields::Known)
}

pub(super) fn verify_bases(value: &Value, rule: Fields) -> Result<()> {
    match value {
        Value::Array(items) => items.iter().try_for_each(|item| verify_bases(item, rule)),
        Value::Object(fields) => {
            let media_shape = media_record_shape(fields, rule);
            fields
                .iter()
                .try_for_each(|(key, value)| verify_field(key, value, media_shape))
        }
        _ => Ok(()),
    }
}

fn verify_field(key: &str, value: &Value, media_shape: Fields) -> Result<()> {
    if media_scalar_field(media_shape, key) {
        // Authored field IDs are data. A field can share a name with a
        // structural proof without giving its value that meaning.
        return Ok(());
    }
    let prefix = match key {
        "content_basis_base64" | "review_basis_base64" | "canonical_basis_base64" => {
            Some("28:checklist.media.canonical.v1")
        }
        "material_definition_base64" => Some("38:checklist.media.material-definition.v1"),
        _ => None,
    };
    if let Some(prefix) = prefix {
        verify_encoded_basis(value, prefix)?;
    }
    verify_bases(value, Fields::Known)
}

fn verify_encoded_basis(value: &Value, prefix: &str) -> Result<()> {
    let bytes = value
        .as_str()
        .and_then(decode_base64)
        .ok_or_else(|| refusal("invalid encoded Swift media basis"))?;
    let text = std::str::from_utf8(&bytes)?;
    if !text.starts_with(prefix) {
        return Err(refusal("unsupported encoded Swift media basis"));
    }
    if contains_swift_capability(text) {
        return Err(refusal(
            "Swift media basis contains a legacy cursor or read capability",
        ));
    }
    Ok(())
}

fn decode_base64(text: &str) -> Option<Vec<u8>> {
    if text.is_empty() || !text.len().is_multiple_of(4) {
        return None;
    }
    let bits = |byte: u8| match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    };
    let mut bytes = Vec::with_capacity(text.len() / 4 * 3);
    let mut chunks = text.as_bytes().as_chunks::<4>().0.iter().peekable();
    while let Some(chunk) = chunks.next() {
        let (a, b) = (bits(chunk[0])?, bits(chunk[1])?);
        bytes.push((a << 2) | (b >> 4));
        if chunk[2] == b'=' && chunk[3] == b'=' && chunks.peek().is_none() && b & 15 == 0 {
            break;
        }
        let c = bits(chunk[2])?;
        bytes.push((b << 4) | (c >> 2));
        if chunk[3] == b'=' && chunks.peek().is_none() && c & 3 == 0 {
            break;
        }
        bytes.push((c << 6) | bits(chunk[3])?);
    }
    Some(bytes)
}
