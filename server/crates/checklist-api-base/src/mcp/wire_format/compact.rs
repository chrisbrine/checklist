use super::{WireEncodeError, added_public_content_bytes};
use crate::framing::ChargedWriter;
use serde_json::{Map, Value};

pub(super) fn write_compact_result(
    w: &mut ChargedWriter<'_>,
    obj: &Map<String, Value>,
    structured: &Value,
) -> Result<usize, WireEncodeError> {
    w.push(b"{")?;
    let (first, existing) = write_compact_entries(w, obj)?;
    w.push(if first {
        br#""structuredContent":"#
    } else {
        br#","structuredContent":"#
    })?;
    let sc_start = w.as_slice().len();
    w.push_json(structured)?;
    let sc_end = w.as_slice().len();
    w.push(b"}")?;
    let sc_str = std::str::from_utf8(&w.as_slice()[sc_start..sc_end]).expect("JSON is UTF-8");
    Ok(added_public_content_bytes(sc_str, existing))
}

fn write_compact_entries(
    w: &mut ChargedWriter<'_>,
    obj: &Map<String, Value>,
) -> Result<(bool, Option<usize>), WireEncodeError> {
    let (mut first, mut existing) = (true, None);
    for (key, value) in obj.iter().filter(|(k, _)| *k != "structuredContent") {
        if key == "content" {
            existing = value.as_array().map(Vec::len);
        }
        if !std::mem::replace(&mut first, false) {
            w.push(b",")?;
        }
        w.push_json(key)?;
        w.push(b":")?;
        w.push_json(value)?;
    }
    Ok((first, existing))
}
