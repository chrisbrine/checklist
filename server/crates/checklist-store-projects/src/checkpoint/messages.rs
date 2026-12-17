//! Post-fetch message semantics hydration for `task_context` recent messages (CL-647, CL-649).
//! Keeps `summary.sql` unchanged so its catalogued query plan remains intact.

use crate::ReadError;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::HashMap;

const META_FIELDS: &[&str] = &[
    "purpose",
    "purpose_label",
    "action_requested",
    "related_tickets",
    "evidence_refs",
    "grants_authority",
    "expected_response",
];

/// Hydrate `origin` and structured Pass 32 metadata onto `summary["recent_messages"]`
/// using one bounded primary-key lookup on `checklist.messages`.
pub async fn hydrate_recent_messages(
    db: &mut PgConnection,
    project: &str,
    summary: &mut Value,
) -> Result<(), ReadError> {
    let ids: Vec<String> = summary["recent_messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item["id"].as_str().map(str::to_owned))
        .collect();
    if ids.is_empty() {
        return Ok(());
    }
    let rows: Vec<(String, String, Value)> = sqlx::query_as(
        "SELECT id::text, CASE origin WHEN 'owner_verified' THEN 'human_ui' ELSE origin END, details
         FROM checklist.messages
         WHERE project_id=$1 AND id=ANY($2::text[])",
    )
    .bind(project)
    .bind(&ids)
    .fetch_all(&mut *db)
    .await?;
    let by_id: HashMap<String, (String, Value)> = rows
        .into_iter()
        .map(|(id, origin, details)| (id, (origin, details)))
        .collect();
    let Some(items) = summary["recent_messages"].as_array_mut() else {
        return Ok(());
    };
    for item in items {
        apply_recent_meta(item, &by_id);
    }
    Ok(())
}

fn apply_recent_meta(item: &mut Value, by_id: &HashMap<String, (String, Value)>) {
    let Some(obj) = item.as_object_mut() else {
        return;
    };
    let Some((origin, details)) = obj
        .get("id")
        .and_then(Value::as_str)
        .and_then(|id| by_id.get(id))
    else {
        return;
    };
    obj.insert("origin".into(), json!(origin));
    for &field in META_FIELDS {
        if let Some(value) = details.get(field).filter(|value| !value.is_null()) {
            obj.insert(field.into(), value.clone());
        }
    }
}
