use axum::http::Uri;
use checklist_api::base::{QueryJson, matches_query_field, named_query};
use checklist_domain::identity::identifier_valid;
use checklist_store_core::Error;
use checklist_store_projects::ReadError;
use serde_json::{Value, json};

pub(super) fn schema(method: &str) -> Option<Value> {
    let fields: &[&str] = match method {
        "storage_status" => &[],
        "backup_retention_get"
        | "backup_retention_status"
        | "diagnostics_summary"
        | "media_navigation" => &[],
        "delivery_host_status" => checklist_api::native_handoff::DELIVERY_STATUS_FIELDS,
        "review_request_get" => &["review_request_id"],
        "media_round_header" => &["round_id"],
        "media_round_page" => &["type_id", "state", "offset"],
        "media_item_get" => &["round_id", "item_id"],
        "media_item_page" | "media_item_counts" => {
            &["round_id", "list", "filter", "limit", "cursor"]
        }
        "media_bulk_get" => &["operation_id"],
        "media_bulk_selection" => &["round_id", "list", "filter", "item_ids"],
        "media_approved_examples" => &["round_id", "item_id", "examples", "expanded", "cursor"],
        _ => return super::super::mcp::named_read_schema(method).cloned(),
    };
    let properties = fields
        .iter()
        .copied()
        .chain((method != "storage_status").then_some("project_id"))
        .map(|field| {
            let property = match field {
                "offset" | "limit" | "expected_revision" => json!({"type":"integer"}),
                "expanded" => json!({"type":"boolean"}),
                "examples" | "filter" | "list" => json!({"type":"object"}),
                "item_ids" => json!({"type":"array","items":{"type":"string"}}),
                _ => json!({"type":"string"}),
            };
            (field.into(), property)
        })
        .collect::<serde_json::Map<String, Value>>();
    Some(json!({"properties":properties,"required":[]}))
}

pub(super) fn validate(method: &str, args: &Value) -> Result<(), ReadError> {
    let schema = schema(method).ok_or(Error::NotFound)?;
    let fields = args.as_object().ok_or(Error::InvalidInput)?;
    for (field, value) in fields {
        if schema["properties"]
            .get(field)
            .is_none_or(|schema| !matches_query_field(value, schema))
        {
            return Err(ReadError::Rule("INVALID_INPUT", json!({"field": field})));
        }
    }
    let required = schema["required"].as_array().map_or(&[][..], Vec::as_slice);
    for field in required.iter().filter_map(Value::as_str) {
        if fields.get(field).is_none_or(|value| {
            method == "review_context" && !identifier_valid(value.as_str().unwrap_or_default())
        }) {
            return Err(missing_detail(method, field));
        }
    }
    Ok(())
}

fn missing_detail(method: &str, field: &str) -> ReadError {
    if method == "review_context" {
        ReadError::Rule("INVALID_INPUT", json!({"field": field}))
    } else {
        Error::InvalidInput.into()
    }
}

pub(super) fn query_arguments(
    uri: &Uri,
    method: &str,
    decoder: &mut QueryJson<'_>,
) -> Result<Value, ReadError> {
    let schema = schema(method).ok_or(Error::NotFound)?;
    if method == "media_bulk_selection"
        && QueryJson::pairs(uri, true)?
            .iter()
            .any(|(field, _)| field == "item_ids")
    {
        return Err(Error::InvalidInput.into());
    }
    let item_filter = matches!(method, "media_item_page" | "media_item_counts");
    named_query(uri, &schema["properties"], item_filter, decoder)
}
