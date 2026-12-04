use crate::Fault;
use serde_json::{Value, json};

pub fn pins(project: &Value) -> Result<&[Value], Fault> {
    array(project, "pinned_decisions")
}

pub fn applicable_decisions(
    pins: &[Value],
    kind: &str,
    tags: &[Value],
) -> Result<Vec<Value>, Fault> {
    let mut selected = Vec::new();
    for (index, pin) in pins.iter().enumerate() {
        if let Some(body) = pin.as_str() {
            selected.push(json!({"id":format!("legacy-{index}"),"body":body,"revision":1}));
            continue;
        }
        let kinds = array(pin, "task_kinds")?;
        let required_tags = array(pin, "tag_ids")?;
        if (kinds.is_empty() || kinds.iter().any(|value| value == kind))
            && (required_tags.is_empty() || required_tags.iter().any(|tag| tags.contains(tag)))
        {
            selected.push(pin.clone());
        }
    }
    Ok(selected)
}

pub fn array<'a>(value: &'a Value, key: &str) -> Result<&'a [Value], Fault> {
    match value.get(key) {
        None => Ok(&[]),
        Some(value) => value
            .as_array()
            .filter(|items| items.len() <= 100)
            .map(Vec::as_slice)
            .ok_or_else(|| Fault::code("INVALID_INPUT")),
    }
}
