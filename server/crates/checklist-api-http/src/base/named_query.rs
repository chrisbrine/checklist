use super::QueryJson;
use crate::media_authoring::apply_item_filter;
use axum::http::Uri;
use checklist_store_core::Error;
use checklist_store_projects::ReadError;
use serde_json::{Map, Value, json};

pub fn named_query(
    uri: &Uri,
    properties: &Value,
    item_filter: bool,
    decoder: &mut QueryJson<'_>,
) -> Result<Value, ReadError> {
    let query = QueryJson::pairs(uri, true)?;
    let mut fields = Map::new();
    let mut filter = None;
    for (key, raw) in query {
        if key == "filter" && filter.is_some() {
            return Err(Error::InvalidInput.into());
        }
        if key == "filter" {
            filter = Some(raw);
            continue;
        }
        let field = properties.get(&key).ok_or(Error::InvalidInput)?;
        insert_scalar(&mut fields, key, raw, field)?;
    }
    if let Some(filter) = filter {
        insert_compound(
            &mut fields,
            properties,
            item_filter,
            decoder.compound(&filter)?,
        )?;
    }
    Ok(Value::Object(fields))
}

fn insert_scalar(
    fields: &mut Map<String, Value>,
    key: String,
    raw: String,
    schema: &Value,
) -> Result<(), Error> {
    if schema["type"] == "array" {
        let item = scalar(raw, &schema["items"]["type"])?;
        fields
            .entry(key)
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .ok_or(Error::InvalidInput)?
            .push(item);
    } else if fields.insert(key, scalar(raw, &schema["type"])?).is_some() {
        return Err(Error::InvalidInput);
    }
    Ok(())
}

fn scalar(raw: String, kind: &Value) -> Result<Value, Error> {
    Ok(match kind.as_str() {
        Some("integer") => json!(raw.parse::<i64>().map_err(|_| Error::InvalidInput)?),
        Some("number") => {
            serde_json::to_value(raw.parse::<f64>().map_err(|_| Error::InvalidInput)?)
                .ok()
                .filter(Value::is_number)
                .ok_or(Error::InvalidInput)?
        }
        Some("boolean") => json!(raw.parse::<bool>().map_err(|_| Error::InvalidInput)?),
        Some("object" | "array") => return Err(Error::InvalidInput),
        _ => json!(raw),
    })
}

fn insert_compound(
    fields: &mut Map<String, Value>,
    properties: &Value,
    item_filter: bool,
    filter: Map<String, Value>,
) -> Result<(), Error> {
    if item_filter {
        fields.insert("filter".into(), Value::Object(filter));
        return apply_item_filter(fields);
    }
    if filter.is_empty() {
        return Err(Error::InvalidInput);
    }
    for (key, value) in filter {
        let schema = properties.get(&key).ok_or(Error::InvalidInput)?;
        if !matches!(schema["type"].as_str(), Some("object" | "array"))
            || !matches_query_field(&value, schema)
            || fields.insert(key, value).is_some()
        {
            return Err(Error::InvalidInput);
        }
    }
    Ok(())
}

pub fn matches_query_field(value: &Value, schema: &Value) -> bool {
    matches_type(value, &schema["type"])
        && value.as_array().is_none_or(|items| {
            items
                .iter()
                .all(|item| matches_type(item, &schema["items"]["type"]))
        })
}

fn matches_type(value: &Value, expected: &Value) -> bool {
    if let Some(types) = expected.as_array() {
        return types.iter().any(|expected| matches_type(value, expected));
    }
    match expected.as_str() {
        Some("string") => value.is_string(),
        Some("integer") => value.is_i64() || value.is_u64(),
        Some("number") => value.is_number(),
        Some("boolean") => value.is_boolean(),
        Some("array") => value.is_array(),
        Some("object") => value.is_object(),
        Some("null") => value.is_null(),
        _ => true,
    }
}
