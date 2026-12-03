mod basis;
mod event;
mod input;
mod redaction;

use basis::verify_bases;
use redaction::{capability, contains_swift_capability, normalize_key, unsafe_locator};

pub(super) use basis::verify_immutable_bases;
pub(super) use event::event;
pub(super) use input::{envelope, epic_status, parse};

use super::{Result, refusal, sqlite::Database};
use serde_json::{Map, Value};

const MAX_EXACT: u64 = 9_007_199_254_740_991;
#[derive(Clone, Copy)]
pub(super) enum Projection {
    Record,
    Event,
    Command,
    Backup,
    Metadata,
}

/// The old journal sometimes has no method name. Only recognized business
/// fields can survive its projection. Typed source records have their own
/// registry and preserve source data under those recognized envelopes.
pub(super) fn project(value: &mut Value, schema: Projection) -> bool {
    filter(value, schema, Fields::Known)
}

#[derive(Clone, Copy)]
enum Fields {
    Known,
    Dynamic,
    MediaTarget,
    MediaIntakeRow,
    Exact(&'static [&'static str]),
    Orchestration,
    MediaMetadata,
}

pub(super) fn record(value: &mut Value, family: &str) -> Result<bool> {
    let rule = match family {
        "media_item_target" => Fields::MediaTarget,
        "media_intake_row" => Fields::MediaIntakeRow,
        _ => Fields::Known,
    };
    verify_bases(value, rule)?;
    Ok(filter(value, Projection::Record, rule))
}

fn is_media_target(fields: &Map<String, Value>) -> bool {
    let string = |key: &str| fields.get(key).is_some_and(Value::is_string);
    if !string("item_id") {
        return false;
    }
    let array = |key: &str| fields.get(key).is_some_and(Value::is_array);
    let item_target = string("type_revision_id") && string("context_id") && array("candidate_ids");
    // Historical examples and worker item reads expose the same map with the
    // exact target and basis, but omit parts of the immutable envelope.
    let item_view = string("target_id")
        && string("review_basis_signature")
        && (array("candidate_ids") || array("slots"));
    item_target || item_view
}

fn media_record_shape(fields: &Map<String, Value>, rule: Fields) -> Fields {
    if matches!(rule, Fields::MediaTarget | Fields::MediaIntakeRow) {
        return rule;
    }
    // Swift keeps these fields in full rows and in the frozen plan's copies,
    // even when it drops the revision and author from a plan entry.
    let string = |key: &str| fields.get(key).is_some_and(Value::is_string);
    if string("import_command_id")
        && string("capture_state")
        && string("disposition")
        && fields.get("source_index").is_some_and(Value::is_u64)
    {
        Fields::MediaIntakeRow
    } else if is_media_target(fields) {
        Fields::MediaTarget
    } else {
        rule
    }
}

fn media_scalar_field(shape: Fields, name: &str) -> bool {
    matches!(
        (shape, name),
        (Fields::MediaTarget | Fields::MediaIntakeRow, "metadata")
            | (Fields::MediaIntakeRow, "columns")
            | (_, "material_metadata")
    )
}

pub(super) fn verify_ready_media_fields(
    db: &Database<'_>,
    target: &Value,
    project: Option<&str>,
) -> Result<()> {
    // Swift can deliberately retain older, incompatible metadata in a target
    // that is not publication-ready. Project its safe scalars as history.
    if target["publication_ready"] != true {
        return Ok(());
    }
    let mut revision = db.query(
        "SELECT data FROM records
        WHERE id=?1 AND type='media_review_type_revision' AND project_id=?2",
    )?;
    revision.bind_optional(1, target["type_revision_id"].as_str())?;
    revision.bind_optional(2, project)?;
    let row = revision
        .next()?
        .ok_or_else(|| refusal("media target lacks its scoped type revision"))?;
    let type_revision = parse(row.text(0)?)?;
    let schema = &type_revision["schema"];
    let values = target["metadata"]
        .as_object()
        .ok_or_else(|| refusal("invalid item-target metadata map"))?;
    let fields = schema["fields"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    if schema["schema_version"] != 1
        || !values.iter().all(|(id, value)| {
            fields
                .iter()
                .find(|field| field["id"].as_str() == Some(id))
                .is_some_and(|field| match field["kind"].as_str() {
                    Some("short_text" | "long_text") => value.as_str().is_some_and(|text| {
                        let max = if field["kind"] == "short_text" {
                            1024
                        } else {
                            65_536
                        };
                        text.len() <= max && (field["required"] != true || !text.trim().is_empty())
                    }),
                    Some("number") => value.as_f64().is_some_and(|number| {
                        let frame_rate =
                            schema["layout"]["frame_rate_field_id"].as_str() == Some(id);
                        number.abs() <= 1e12 && (!frame_rate || (1.0..=240.0).contains(&number))
                    }),
                    Some("boolean") => value.is_boolean(),
                    Some("choice") => {
                        value.is_string()
                            && field["choices"]
                                .as_array()
                                .is_some_and(|choices| choices.contains(value))
                    }
                    _ => false,
                })
        })
    {
        return Err(refusal(
            "item-target metadata disagrees with its Swift type revision",
        ));
    }
    Ok(())
}

const ORCHESTRATION_FIELDS: &str = "
    id session_id principal session_authorization_generation execution_domain provider actor_display
    state started_at revision previous_orchestration_id resumed_from_orchestration_id
    missed_note_orchestration_ids missed_note_windows missed_note_delivery_pending native_closure_ref
    resume_reason progress takeover_from_orchestration_id takeover_reason takeover_context takeover_notice
    owner_finish_reason recovery_finish_reason finished_by_principal finished_by_authorization_generation
    last_checkpoint finished_at health_progress_at health_progress_id health_progress_digest updated_at
    resumed_by_orchestration_id resumed_by_principal resumed_by_authorization_generation
    taken_over_by_orchestration_id taken_over_by_session_id
";

fn filter(value: &mut Value, schema: Projection, rule: Fields) -> bool {
    match value {
        Value::Array(items) => items
            .iter_mut()
            .fold(false, |changed, item| filter(item, schema, rule) | changed),
        Value::Object(fields) => filter_object(fields, schema, rule),
        Value::String(text) if contains_swift_capability(text) => {
            *value = Value::Null;
            true
        }
        other => {
            convert_wide_integer(other);
            false
        }
    }
}

fn filter_object(fields: &mut Map<String, Value>, schema: Projection, rule: Fields) -> bool {
    let mut changed = false;
    let media_shape = media_record_shape(fields, rule);
    fields.retain(|name, value| {
        if remove_field(name, value, schema, rule) {
            changed = true;
            return false;
        }
        let child = child_fields(name, rule, media_shape);
        changed |= match child {
            Fields::MediaMetadata => media_scalar_map(value, name == "columns"),
            _ => filter(value, schema, child),
        };
        true
    });
    changed
}

fn remove_field(name: &str, value: &Value, schema: Projection, rule: Fields) -> bool {
    let normalized = normalize_key(name);
    let allowed = match rule {
        Fields::Exact(names) => names.contains(&name),
        Fields::Orchestration => ORCHESTRATION_FIELDS
            .split_ascii_whitespace()
            .any(|key| key == name),
        Fields::Dynamic => true,
        Fields::Known | Fields::MediaTarget | Fields::MediaIntakeRow => allowed(name, schema),
        Fields::MediaMetadata => unreachable!("handled before generic recursion"),
    };
    capability(&normalized)
        || contains_swift_capability(name)
        || !allowed
        || (matches!(name, "data" | "bytes")
            && (value.is_string() || value.is_array())
            && matches!(schema, Projection::Command | Projection::Backup))
        || value.as_str().is_some_and(contains_swift_capability)
        || value
            .as_str()
            .is_some_and(|text| unsafe_locator(name, schema, text))
}

fn child_fields(name: &str, rule: Fields, media_shape: Fields) -> Fields {
    match (rule, name) {
        (Fields::Exact(_), "orchestration") => Fields::Orchestration,
        (Fields::Orchestration, "missed_note_windows") => {
            Fields::Exact(&["native_closure_ref", "cutover_ref"])
        }
        (Fields::Orchestration, "takeover_notice") => Fields::Exact(&[
            "message_id",
            "recipient_session_id",
            "deliveries",
            "delivery_status",
            "native_push",
        ]),
        (_, name) if media_scalar_field(media_shape, name) => Fields::MediaMetadata,
        _ if is_data_map(name) => Fields::Dynamic,
        _ => Fields::Known,
    }
}

// Schema field IDs and source column IDs are authored data. Swift also accepts
// explicit null in source columns.
fn media_scalar_map(value: &mut Value, allow_null: bool) -> bool {
    let Some(fields) = value.as_object_mut() else {
        *value = Value::Null;
        return true;
    };
    let before = fields.len();
    fields.retain(|id, scalar| {
        let valid = !id.trim().is_empty()
            && id.len() <= 256
            && !id.chars().any(char::is_control)
            && !contains_swift_capability(id)
            && match scalar {
                Value::String(text) => !contains_swift_capability(text),
                Value::Number(_) | Value::Bool(_) => true,
                Value::Null => allow_null,
                _ => false,
            };
        convert_wide_integer(scalar);
        valid
    });
    fields.len() != before
}

fn convert_wide_integer(value: &mut Value) {
    match value {
        Value::Number(n)
            if n.as_u64().is_some_and(|n| n > MAX_EXACT)
                || n.as_i64().is_some_and(|n| n.unsigned_abs() > MAX_EXACT) =>
        {
            *value = Value::String(n.to_string());
        }
        _ => {}
    }
}

fn is_data_map(name: &str) -> bool {
    matches!(
        name,
        "counts"
            | "counts_by_state"
            | "retained_reasons"
            | "retained_counts"
            | "tags_by_id"
            | "project_mapping"
            | "task_mapping"
            | "record_mapping"
            | "participant_generations"
            | "authorization_generations"
            | "field_values"
            | "values_by_field"
            | "schema_properties"
            | "explicit_metadata"
            | "properties"
            | "answers"
            | "source_revisions"
    )
}

fn allowed(name: &str, schema: Projection) -> bool {
    // Keep only scoped proof for old backup command results. The import can
    // reauthorize a reference but can never reuse a legacy local path.
    if matches!(schema, Projection::Backup) {
        return matches!(
            name,
            "data"
                | "command_id"
                | "error"
                | "code"
                | "details"
                | "reason"
                | "message"
                | "command_outcome"
                | "format"
                | "manifest_sha256"
                | "operation_id"
                | "status"
                | "restore_supported"
                | "writer_lease_seconds"
                | "receipt_id"
                | "incarnation"
                | "source_incarnation"
                | "source_store_id"
                | "project_id"
                | "retention_days"
        );
    }
    common_fields().contains(name)
}

fn common_fields() -> &'static std::collections::BTreeSet<&'static str> {
    use std::sync::OnceLock;
    static FIELDS: OnceLock<std::collections::BTreeSet<&str>> = OnceLock::new();
    FIELDS.get_or_init(|| {
        include_str!("fields.txt")
            .split_ascii_whitespace()
            .collect()
    })
}

pub(super) fn is_pruned(value: &Value) -> bool {
    value["pruned"] == true && value.get("data").is_none()
}

pub(super) fn command_shape(value: &Value) -> Result<(&'static str, Projection)> {
    if !value.is_object() {
        return Err(refusal("command result is not a JSON envelope"));
    }
    if is_pruned(value) || value["attachment_read_expired"] == true {
        return Ok(("tombstoned", Projection::Command));
    }
    let body = value.get("data").unwrap_or(value);
    if body["format"] == "checklist-store-snapshot" && body["status"] == "complete" {
        return Ok(("retained", Projection::Backup));
    }
    if body.get("base64").is_some()
        || body.get("content_base64").is_some()
        || body.get("attachment_read").is_some()
        || value.get("_attachment_read").is_some()
        || body.get("read_handle").is_some()
    {
        return Ok(("redacted", Projection::Command));
    }
    Ok(("retained", Projection::Command))
}

pub(super) fn command_body(
    value: Value,
    projection: Projection,
    disposition: &str,
) -> Result<(Value, bool)> {
    if disposition == "tombstoned" {
        let mut body = if value["attachment_read_expired"] == true {
            serde_json::json!({"attachment_read_expired":true})
        } else {
            serde_json::json!({"pruned":true})
        };
        if let Some(days) = value["retention_days"].as_u64() {
            body["retention_days"] = days.into();
        }
        return Ok((body, false));
    }
    let mut result = value;
    verify_immutable_bases(&result)?;
    let changed = project(&mut result, projection);
    Ok((result, changed))
}
