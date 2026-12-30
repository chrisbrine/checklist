use crate::named_query::{matches_query_field, named_query};
use axum::http::Uri;
use checklist_api_base::{QueryError, QueryJson};
use checklist_domain::identity::identifier_valid;
use checklist_store_core::Error;
use checklist_store_projects::{Read, ReadError};
use serde_json::{Value, json};
use std::{collections::HashMap, sync::OnceLock};

const EXTRA_SCHEMA_METHODS: &[&str] = &[
    "storage_status",
    "backup_retention_get",
    "backup_retention_status",
    "diagnostics_summary",
    "media_navigation",
    "delivery_host_status",
    "review_request_get",
    "media_round_header",
    "media_round_page",
    "media_item_get",
    "media_item_page",
    "media_item_counts",
    "media_bulk_get",
    "media_bulk_selection",
    "media_approved_examples",
];

fn extra_schemas() -> &'static HashMap<&'static str, Value> {
    static CACHE: OnceLock<HashMap<&'static str, Value>> = OnceLock::new();
    CACHE.get_or_init(|| {
        EXTRA_SCHEMA_METHODS
            .iter()
            .filter_map(|&method| {
                let fields = extra_schema_fields(method)?;
                let properties = fields
                    .iter()
                    .copied()
                    .chain((method != "storage_status").then_some("project_id"))
                    .map(|field| (field.into(), schema_property(field)))
                    .collect::<serde_json::Map<String, Value>>();
                Some((method, json!({"properties":properties,"required":[]})))
            })
            .collect()
    })
}

fn schema_ref(method: &str) -> Option<&'static Value> {
    extra_schemas()
        .get(method)
        .or_else(|| checklist_api_catalog::named_read_schema(method))
}

pub fn schema(method: &str) -> Option<Value> {
    schema_ref(method).cloned()
}

fn extra_schema_fields(method: &str) -> Option<&'static [&'static str]> {
    Some(match method {
        "storage_status"
        | "backup_retention_get"
        | "backup_retention_status"
        | "diagnostics_summary"
        | "media_navigation" => &[],
        "delivery_host_status" => checklist_api_catalog::DELIVERY_STATUS_FIELDS,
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
        _ => return None,
    })
}

fn schema_property(field: &str) -> Value {
    match field {
        "offset" | "limit" | "expected_revision" => json!({"type":"integer"}),
        "expanded" => json!({"type":"boolean"}),
        "examples" | "filter" | "list" => json!({"type":"object"}),
        "item_ids" => json!({"type":"array","items":{"type":"string"}}),
        _ => json!({"type":"string"}),
    }
}

pub fn validate(method: &str, args: &Value) -> Result<(), ReadError> {
    let schema = schema_ref(method).ok_or(Error::NotFound)?;
    let fields = args
        .as_object()
        .ok_or_else(|| invalid_input("arguments", "JSON object"))?;
    for (field, value) in fields {
        let Some(prop) = schema["properties"].get(field) else {
            return Err(invalid_input(field, "declared parameter of this tool"));
        };
        if !matches_query_field(value, prop) {
            return Err(invalid_input(
                field,
                prop["type"].as_str().unwrap_or("valid value"),
            ));
        }
    }
    let check_id = matches!(
        method,
        "review_context" | "review_prepare" | "work_submit_prepare" | "review_prepare_assessment"
    );
    for field in schema["required"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        let Some(value) = fields.get(field) else {
            return Err(invalid_input(field, "required field"));
        };
        if check_id && !identifier_valid(value.as_str().unwrap_or_default()) {
            return Err(invalid_input(field, "non-empty valid identifier"));
        }
    }
    if method == "work_validate"
        && !matches!(
            fields.get("operation").and_then(Value::as_str),
            Some("work_submit" | "batch_submit" | "review_record" | "batch_review_record")
        )
    {
        return Err(invalid_input(
            "operation",
            "one of work_submit, batch_submit, review_record, batch_review_record",
        ));
    }
    Ok(())
}

fn invalid_input(field: &str, expected: &str) -> ReadError {
    ReadError::Rule(
        "INVALID_INPUT",
        json!({"field": field, "expected": expected}),
    )
}

pub fn query_arguments(
    uri: &Uri,
    method: &str,
    decoder: &mut QueryJson<'_>,
) -> Result<Value, ReadError> {
    let schema = schema_ref(method).ok_or(Error::NotFound)?;
    if method == "media_bulk_selection"
        && QueryJson::pairs(uri, true)?
            .iter()
            .any(|(field, _)| field == "item_ids")
    {
        return Err(Error::InvalidInput.into());
    }
    let item_filter = matches!(method, "media_item_page" | "media_item_counts");
    named_query(uri, &schema["properties"], item_filter, decoder).map_err(|error| match error {
        QueryError::InvalidInput => Error::InvalidInput.into(),
        QueryError::Busy => ReadError::Rule("PROJECTION_BUSY", json!({})),
    })
}

/// The arguments of a project read without the scope that its route carries.
/// project_resolve keeps project_id as its explicit selection (CL-637).
/// triage_list excludes archived Triages by default unless explicitly requested (CL-719).
pub fn project_query(method: &str, args: &Value) -> Value {
    let mut query = args.clone();
    let Some(fields) = query.as_object_mut() else {
        return query;
    };
    if method != "project_resolve" {
        fields.remove("project_id");
    }
    if method == "triage_list" && fields.get("include_archived").is_none_or(Value::is_null) {
        fields.insert("include_archived".into(), json!(false));
    }
    if matches!(method, "task_get" | "attachment_list") {
        fields.remove("task_id");
        fields.remove("key");
    }
    query
}

pub fn ticket_read<'a>(project: &'a str, args: &'a Value) -> Result<Read<'a>, Error> {
    args["task_id"]
        .as_str()
        .map(|id| Read::Ticket(project, id))
        .or_else(|| {
            args["key"]
                .as_str()
                .map(|key| Read::TicketKey(project, key))
        })
        .ok_or(Error::InvalidInput)
}
