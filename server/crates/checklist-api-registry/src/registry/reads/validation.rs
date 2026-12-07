use axum::http::Uri;
use checklist_api::base::{QueryJson, matches_query_field, named_query};
use checklist_store_core::Error;
use checklist_store_projects::ReadError;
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
        if !matches_query_field(value, field_schema) {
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

pub(super) fn query_arguments(
    uri: &Uri,
    method: &str,
    decoder: &mut QueryJson<'_>,
) -> Result<Value, ReadError> {
    let schema = schema(method).ok_or(Error::NotFound)?;
    let item_filter = matches!(method, "media_item_page" | "media_item_counts");
    named_query(uri, &schema["properties"], item_filter, decoder)
}
