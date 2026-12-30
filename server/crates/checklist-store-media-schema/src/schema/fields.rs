use super::ShapeError;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

pub(super) struct Field<'a> {
    pub(super) kind: &'a str,
    pub(super) required: bool,
    pub(super) material: bool,
    pub(super) choices: BTreeSet<&'a str>,
}

pub(super) fn parse_fields(
    value: Option<&Value>,
    slots: bool,
) -> Result<BTreeMap<&str, Field<'_>>, ShapeError> {
    let (limit, kinds, keys): (_, &[_], &[_]) = if slots {
        (
            8,
            &["image", "video", "audio", "text"],
            &["id", "label", "kind", "required", "material"],
        )
    } else {
        (
            20,
            &["short_text", "long_text", "number", "boolean", "choice"],
            &["id", "label", "kind", "required", "material", "choices"],
        )
    };
    let mut out = BTreeMap::new();
    for entry in array(value, limit)? {
        let (id, field) = parse_one_field(entry, kinds, keys)?;
        if out.insert(id, field).is_some() {
            return Err(ShapeError);
        }
    }
    Ok(out)
}

fn parse_one_field<'a>(
    entry: &'a Value,
    kinds: &[&str],
    keys: &[&str],
) -> Result<(&'a str, Field<'a>), ShapeError> {
    let map = object(entry, keys)?;
    let (id, kind) = (identifier(&entry["id"])?, text(&entry["kind"], 32)?);
    let choices = identifiers(map.get("choices"), 64)?;
    let bad_choices = if kind == "choice" {
        choices.is_empty()
    } else {
        map.contains_key("choices")
    };
    if !kinds.contains(&kind) || bad_choices {
        return Err(ShapeError);
    }
    if let Some(label) = map.get("label") {
        text(label, 256)?;
    }
    let field = Field {
        kind,
        choices,
        required: boolean(map.get("required"), false)?,
        material: boolean(map.get("material"), true)?,
    };
    Ok((id, field))
}

pub(super) fn object<'a>(
    value: &'a Value,
    keys: &[&str],
) -> Result<&'a Map<String, Value>, ShapeError> {
    value
        .as_object()
        .filter(|m| m.keys().all(|k| keys.contains(&k.as_str())))
        .ok_or(ShapeError)
}

pub(super) fn array(value: Option<&Value>, limit: usize) -> Result<&[Value], ShapeError> {
    match value {
        None => Ok(&[]),
        Some(v) => v
            .as_array()
            .filter(|a| a.len() <= limit)
            .map(Vec::as_slice)
            .ok_or(ShapeError),
    }
}

pub(super) fn boolean(value: Option<&Value>, default: bool) -> Result<bool, ShapeError> {
    value.map_or(Ok(default), |v| v.as_bool().ok_or(ShapeError))
}

pub(super) fn text(value: &Value, limit: usize) -> Result<&str, ShapeError> {
    value
        .as_str()
        .filter(|s| s.len() <= limit && !s.trim().is_empty())
        .ok_or(ShapeError)
}

pub(super) fn identifier(value: &Value) -> Result<&str, ShapeError> {
    text(value, 256)
        .ok()
        .filter(|s| !s.chars().any(char::is_control))
        .ok_or(ShapeError)
}

pub(super) fn identifiers(
    value: Option<&Value>,
    limit: usize,
) -> Result<BTreeSet<&str>, ShapeError> {
    let values = array(value, limit)?;
    let ids: BTreeSet<_> = values.iter().map(identifier).collect::<Result<_, _>>()?;
    (ids.len() == values.len()).then_some(ids).ok_or(ShapeError)
}

pub fn frame_rate(value: &Value) -> Result<f64, ShapeError> {
    value
        .as_f64()
        .filter(|n| (1.0..=240.0).contains(n))
        .ok_or(ShapeError)
}
