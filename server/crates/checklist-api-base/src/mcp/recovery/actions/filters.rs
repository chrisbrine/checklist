//! Safe filter preservation for `CURSOR_RESET` recovery next actions (CL-705).

use super::super::targets::safe_id;
use serde_json::{Map, Value, json};

pub(super) fn copy_cursor_filters(source: &Value, args: &mut Map<String, Value>) {
    if let Some(text) = safe_text(&source["text"]) {
        args.insert("text".into(), json!(text));
    }
    for key in ["keys", "status_ids", "fields", "action_types"] {
        if let Some(values) = safe_filter_list(&source[key], key == "keys") {
            args.insert(key.into(), json!(values));
        }
    }
    for key in ["archived", "include_ended", "include_suggestions"] {
        if let Some(flag) = source[key].as_bool() {
            args.insert(key.into(), json!(flag));
        }
    }
    if let Some(limit) = source["limit"].as_i64().filter(|&n| n > 0) {
        args.insert("limit".into(), json!(limit));
    }
}

fn safe_text(value: &Value) -> Option<&str> {
    let text = value.as_str()?;
    (!text.contains('\0') && text.chars().count() <= 4000).then_some(text)
}

fn safe_filter_list(value: &Value, allow_wide_key: bool) -> Option<Vec<&str>> {
    let items = value.as_array()?;
    if items.len() > 200 {
        return None;
    }
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let valid = if allow_wide_key {
            item.as_str()
                .filter(|s| !s.is_empty() && s.len() <= 4000 && !s.contains('\0'))
        } else {
            safe_id(item)
        }?;
        out.push(valid);
    }
    Some(out)
}
