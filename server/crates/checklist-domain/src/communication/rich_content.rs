use crate::identity::InvalidIdentity;
use serde_json::value::RawValue;
use std::collections::BTreeMap;

mod number;

/// Canonicalize the companion without losing the original numeric tokens.
/// The command decoder checks unique keys before calling this function.
pub fn canonical_content(value: &RawValue) -> Result<String, InvalidIdentity> {
    let mut result = String::new();
    canonical(value, &mut result).ok_or(InvalidIdentity)?;
    Ok(result)
}

fn canonical(value: &RawValue, out: &mut String) -> Option<()> {
    let raw = value.get();
    // All accepted v1 object fields have fixed ASCII names.
    match raw.as_bytes().first()? {
        b'{' => canonical_object(raw, out)?,
        b'[' => canonical_array(raw, out)?,
        b'-' | b'0'..=b'9' => out.push_str(&number::canonical(raw)?),
        b'"' => {
            let string: String = serde_json::from_str(raw).ok()?;
            out.push_str(
                &serde_json::to_string(&string).expect("serializing a string is infallible"),
            );
        }
        _ => out.push_str(raw),
    }
    Some(())
}

fn canonical_object(raw: &str, out: &mut String) -> Option<()> {
    let map: BTreeMap<String, &RawValue> = serde_json::from_str(raw).ok()?;
    out.push('{');
    for (index, (key, value)) in map.into_iter().enumerate() {
        if index != 0 {
            out.push(',');
        }
        out.push_str(&serde_json::to_string(&key).expect("serializing a string is infallible"));
        out.push(':');
        canonical(value, out)?;
    }
    out.push('}');
    Some(())
}

fn canonical_array(raw: &str, out: &mut String) -> Option<()> {
    let values: Vec<&RawValue> = serde_json::from_str(raw).ok()?;
    out.push('[');
    for (index, value) in values.into_iter().enumerate() {
        if index != 0 {
            out.push(',');
        }
        canonical(value, out)?;
    }
    out.push(']');
    Some(())
}
