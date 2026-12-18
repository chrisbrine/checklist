use checklist_store_projects::Fault;
use serde_json::{Value, json};

pub(super) fn apply_patch(
    before: &Value,
    patch: &serde_json::Map<String, Value>,
    details: &mut Value,
) -> Result<i64, Fault> {
    let changes =
        i64::from(patch.contains_key("brief")) + i64::from(patch.contains_key("acceptance"));
    if let Some(value) = patch.get("acceptance") {
        let items = checklist_domain::acceptance::normalize_items(value).map_err(|(f, exp)| {
            Fault::Rule("INVALID_INPUT", json!({"field": f, "expected": exp}))
        })?;
        details["acceptance"] = json!(items);
    }
    if changes != 0 {
        let base = before["acceptance_revision"].as_i64().unwrap_or(1);
        details["acceptance_revision"] = json!(base + changes);
    }
    Ok(changes)
}
