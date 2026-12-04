use axum::{extract::Query, http::Uri};
use checklist_store_core::Error;
use serde_json::{Value, json};

pub(super) fn schema(method: &str) -> Option<Value> {
    let fields: &[&str] = match method {
        "storage_status" => &[],
        "backup_retention_get" | "backup_retention_status" => &["project_id"],
        "diagnostics_summary" => &["project_id"],
        "review_request_get" => &["project_id", "review_request_id"],
        "media_navigation" => &["project_id"],
        "media_round_header" => &["project_id", "round_id"],
        "media_round_page" => &["project_id", "type_id", "state", "offset"],
        "media_item_get" => &["project_id", "round_id", "item_id"],
        "media_item_page" | "media_item_counts" => &[
            "project_id",
            "round_id",
            "list",
            "filter",
            "limit",
            "cursor",
        ],
        "media_bulk_get" => &["project_id", "operation_id"],
        "media_approved_examples" => &[
            "project_id",
            "round_id",
            "item_id",
            "examples",
            "expanded",
            "cursor",
        ],
        _ => return super::super::mcp::named_read_schema(method).cloned(),
    };
    let properties = fields
        .iter()
        .map(|&field| {
            let kind = match field {
                "offset" | "limit" => "integer",
                "expanded" => "boolean",
                "examples" | "filter" | "list" => "object",
                _ => "string",
            };
            (field.into(), json!({"type":kind}))
        })
        .collect::<serde_json::Map<String, Value>>();
    Some(json!({"properties":properties,"required":[]}))
}

pub(super) fn validate(method: &str, args: &Value) -> Result<(), Error> {
    let schema = schema(method).ok_or(Error::NotFound)?;
    let fields = args.as_object().ok_or(Error::InvalidInput)?;
    for (field, value) in fields {
        let field_schema = schema["properties"].get(field).ok_or(Error::InvalidInput)?;
        if !matches_type(value, &field_schema["type"]) {
            return Err(Error::InvalidInput);
        }
        if let Some(items) = value.as_array()
            && !items
                .iter()
                .all(|item| matches_type(item, &field_schema["items"]["type"]))
        {
            return Err(Error::InvalidInput);
        }
    }
    if schema["required"].as_array().is_some_and(|required| {
        required.iter().any(|field| {
            field
                .as_str()
                .is_some_and(|field| !fields.contains_key(field))
        })
    }) {
        return Err(Error::InvalidInput);
    }
    Ok(())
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

pub(super) fn query_arguments(uri: &Uri, method: &str) -> Result<Value, Error> {
    let escaped: Uri = format!("/?{}", uri.query().unwrap_or("").replace('+', "%2B"))
        .parse()
        .map_err(|_| Error::InvalidInput)?;
    let Query(raw) =
        Query::<Vec<(String, String)>>::try_from_uri(&escaped).map_err(|_| Error::InvalidInput)?;
    arguments(raw, method)
}

pub(super) fn arguments(query: Vec<(String, String)>, method: &str) -> Result<Value, Error> {
    let schema = schema(method).ok_or(Error::NotFound)?;
    let mut fields = serde_json::Map::new();
    for (key, raw) in query {
        let field = schema["properties"].get(&key).ok_or(Error::InvalidInput)?;
        if field["type"] == "array" {
            let values = fields.entry(key).or_insert_with(|| json!([]));
            values
                .as_array_mut()
                .ok_or(Error::InvalidInput)?
                .push(json!(raw));
            continue;
        }
        let value = match field["type"].as_str() {
            Some("integer") => json!(raw.parse::<i64>().map_err(|_| Error::InvalidInput)?),
            Some("boolean") => json!(raw.parse::<bool>().map_err(|_| Error::InvalidInput)?),
            Some("object") => return Err(Error::InvalidInput),
            _ => json!(raw),
        };
        if fields.insert(key, value).is_some() {
            return Err(Error::InvalidInput);
        }
    }
    Ok(Value::Object(fields))
}
