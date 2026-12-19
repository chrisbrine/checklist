//! CL-715 oracle: the expected narrow rows derived from full `task_list` rows, and the
//! field sets the cases read.
use serde_json::{Value, json};

/// A title-only read.
pub(crate) const TITLE: &[&str] = &["title"];

/// A mixed read: common columns, derived readiness and blockers, tags and a small
/// custom field.
pub(crate) const MIXED: &[&str] = &[
    "title",
    "status_name",
    "effective_readiness",
    "pickup_eligible",
    "priority",
    "tags",
    "estimate",
    "blocked_reason",
    "prerequisite_blockers",
];

/// Every derived field, the column fields and detail keys that collide with columns or
/// hold null.
pub(crate) const DERIVED: &[&str] = &[
    "needs_epic",
    "queue_eligible",
    "assignee",
    "canonical_task_id",
    "tag_ids",
    "active_attention",
    "status_reason",
    "prerequisites",
    "prerequisite_ids",
    "required_prerequisite_ids",
    "prerequisites_satisfied",
    "work_health",
    "disposition",
    "null_custom",
    "created_at",
    "updated_at",
    "order",
    "archived",
    "trashed",
    "status",
    "status_id",
    "status_category",
    "project_id",
    "epic_id",
    "kind",
    "readiness",
    "current_manifest_id",
    "active_attempt_id",
    "active_verification_request_id",
    "duplicate_of_task_id",
    "planned_assignee",
    "acceptance_revision",
    "origin",
    "created_by",
];

/// The wide values: requesting them must still return them.
pub(crate) const WIDE: &[&str] = &["risk_notes", "brief", "body", "acceptance", "title"];

const COMPACT: [&str; 11] = [
    "id",
    "key",
    "revision",
    "title",
    "status_name",
    "status_category",
    "priority",
    "effective_readiness",
    "pickup_eligible",
    "epic_id",
    "prerequisite_blockers",
];
const BLOCKER_FIELDS: [&str; 4] = ["task_id", "key", "status_name", "legacy_reference"];

pub(crate) fn restrict(row: &Value, fields: &[&str]) -> Value {
    let kept = fields
        .iter()
        .filter_map(|&field| Some((field.to_owned(), row.get(field)?.clone())));
    Value::Object(kept.collect())
}

/// A named-field row: the fields plus the identity every named row keeps.
pub(crate) fn named_of(full: &Value, fields: &[&str]) -> Value {
    let mut all = vec!["id", "key", "revision"];
    all.extend_from_slice(fields);
    restrict(full, &all)
}

/// A compact row: the compact fields with at most five concise blockers.
pub(crate) fn compact_of(full: &Value) -> Value {
    let mut row = restrict(full, &COMPACT);
    let fields = row.as_object_mut().unwrap();
    let blockers = match fields.remove("prerequisite_blockers") {
        Some(Value::Array(blockers)) => blockers,
        _ => Vec::new(),
    };
    if blockers.is_empty() {
        return row;
    }
    let concise: Vec<Value> = blockers
        .iter()
        .take(5)
        .map(|edge| {
            let kept = BLOCKER_FIELDS
                .iter()
                .filter_map(|&f| Some((f.to_owned(), edge.get(f).filter(|v| !v.is_null())?)));
            Value::Object(kept.map(|(f, v)| (f, v.clone())).collect())
        })
        .collect();
    fields.insert("blockers".into(), json!(concise));
    if blockers.len() > 5 {
        fields.insert("blockers_truncated".into(), json!(true));
        fields.insert("blocker_count".into(), json!(blockers.len()));
    }
    row
}

pub(crate) fn tasks(reply: &Value) -> &[Value] {
    reply["tasks"]
        .as_array()
        .unwrap_or_else(|| panic!("tasks: {reply}"))
}

/// The same page metadata: counts, `has_more` and which cursors exist.
pub(crate) fn assert_same_page(narrow: &Value, full: &Value) {
    for field in ["total", "has_more"] {
        assert_eq!(narrow[field], full[field], "{field}");
    }
    for cursor in ["next_cursor", "previous_cursor"] {
        assert_eq!(
            narrow[cursor].is_string(),
            full[cursor].is_string(),
            "{cursor}"
        );
    }
}
