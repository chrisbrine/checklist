//! Bounded inputs common to communication transactions.
use checklist_store_projects::{Fault, id, string};
use serde_json::{Value, json};

pub fn required_id<'a>(args: &'a Value, key: &str) -> Result<&'a str, Fault> {
    id(&args[key])
}

pub fn optional_id<'a>(args: &'a Value, key: &str) -> Result<Option<&'a str>, Fault> {
    args.get(key).map(id).transpose()
}

pub fn required_text<'a>(args: &'a Value, key: &str, max: usize) -> Result<&'a str, Fault> {
    string(&args[key], max, false)
}

pub fn optional_text<'a>(args: &'a Value, key: &str, max: usize) -> Result<Option<&'a str>, Fault> {
    args.get(key)
        .map(|value| string(value, max, true))
        .transpose()
}

pub fn flag(args: &Value, key: &str, fallback: bool) -> Result<bool, Fault> {
    args.get(key).map_or(Ok(fallback), |value| {
        value.as_bool().ok_or_else(|| Fault::code("INVALID_INPUT"))
    })
}

pub fn positive_string(value: &Value) -> Result<i64, Fault> {
    value
        .as_str()
        .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|s| s.parse().ok())
        .filter(|n| *n > 0)
        .ok_or_else(|| Fault::code("INVALID_INPUT"))
}

pub fn changed(code: &'static str, reason: &str) -> Fault {
    Fault::Rule(code, json!({"reason":reason}))
}
