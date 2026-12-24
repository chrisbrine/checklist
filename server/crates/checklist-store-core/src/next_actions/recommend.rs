//! Top-level `recommended_next_step` formatters preserving delivery routes and
//! callable next-read contracts (CL-722).

use super::model::{judgment, service_info_read};
use serde_json::{Map, Value, json};

const PRESERVED_FIELDS: &[&str] = &[
    "read_route",
    "delivery_id",
    "message_id",
    "triage_id",
    "request_id",
    "attempt_id",
    "cleanup_job_id",
];

/// Format the top `recommended_next_step` from the winning prioritized item,
/// preserving `next_read`, `action_template`, `missing_inputs`, `judgment_needed`,
/// and any original delivery `read_route`.
pub fn format_recommended_next_step(item: &Value, unchecked: bool) -> Value {
    let mut rec = Map::from_iter([
        (
            "kind".into(),
            json!(
                item["kind"]
                    .as_str()
                    .or_else(|| item["claim_state"].as_str())
                    .unwrap_or("work")
            ),
        ),
        ("complete".into(), json!(!unchecked)),
        ("urgent_candidates_unchecked".into(), json!(unchecked)),
        ("project_id".into(), item["project_id"].clone()),
        ("task_id".into(), item["task_id"].clone()),
        ("key".into(), item["key"].clone()),
        (
            "title".into(),
            json!(item["title"].as_str().or_else(|| item["name"].as_str())),
        ),
        ("responsible_role".into(), item["responsible_role"].clone()),
        ("reason".into(), item["reason"].clone()),
        ("next_action".into(), item["next_action"].clone()),
        ("next_read".into(), item["next_read"].clone()),
        ("action_template".into(), item["action_template"].clone()),
        (
            "missing_inputs".into(),
            if item["missing_inputs"].is_array() {
                item["missing_inputs"].clone()
            } else {
                json!([])
            },
        ),
        (
            "judgment_needed".into(),
            if item["judgment_needed"].is_object() {
                item["judgment_needed"].clone()
            } else {
                judgment(false, "none", "Follow next_read to inspect this item.")
            },
        ),
    ]);
    for &field in PRESERVED_FIELDS {
        if let Some(val) = item.get(field).filter(|v| !v.is_null()) {
            rec.insert(field.into(), val.clone());
        }
    }
    Value::Object(rec)
}

/// Format an `incomplete_scan` recommendation pointing at the sealed `my_work` continuation.
pub fn format_incomplete_scan(
    project: Option<&str>,
    urgent: bool,
    reason: &str,
    continuation: Option<&Value>,
) -> Value {
    let next_read = continuation.cloned().unwrap_or_else(|| {
        service_info_read("Inspect active session scope before re-running my_work.")
    });
    json!({
        "kind": "incomplete_scan",
        "complete": false,
        "urgent_candidates_unchecked": urgent,
        "project_id": project,
        "task_id": null,
        "key": null,
        "title": null,
        "responsible_role": "recipient",
        "reason": reason,
        "next_action": continuation,
        "next_read": next_read,
        "action_template": null,
        "missing_inputs": [],
        "judgment_needed": judgment(
            false,
            "none",
            "Continue the bounded my_work scan with the sealed cursor before concluding the queue is idle.",
        ),
    })
}

/// Format an honest `idle` recommendation when the bounded scan finished completely.
pub fn format_idle() -> Value {
    let reason = "No active claims, urgent attention items, or eligible tickets in scope.";
    json!({
        "kind": "idle",
        "complete": true,
        "urgent_candidates_unchecked": false,
        "responsible_role": "none",
        "reason": reason,
        "next_action": null,
        "next_read": null,
        "action_template": null,
        "missing_inputs": [],
        "judgment_needed": judgment(false, "none", reason),
    })
}
