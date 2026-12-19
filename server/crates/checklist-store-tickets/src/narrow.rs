//! CL-715: `task_list` row values. A full read loads whole rows; a compact or named read
//! asks SQL for only the requested keys and the stored values that its derived fields
//! read, so unrequested briefs, acceptance and wide custom fields never reach Rust. A
//! narrow row equals the full row restricted to those keys, so the shared projection
//! derives the same values.
use crate::{ProjectionFields, project_many, raw_many};
use checklist_store_core::Error;
use serde_json::Value;
use sqlx::PgConnection;
use std::collections::{BTreeSet, HashMap};

/// The stored values that `queue_eligible` reads; readiness and pickup derive from it.
const QUEUE_INPUTS: [&str; 6] = [
    "disposition",
    "archived",
    "trashed",
    "purged",
    "active_attempt_id",
    "active_verification_request_id",
];

/// The rows of `tasks` with `fields` projected, by ticket ID; every ticket must exist.
/// No fields means full rows.
pub async fn projected_many(
    db: &mut PgConnection,
    project: &str,
    tasks: &[&str],
    fields: &BTreeSet<String>,
) -> Result<HashMap<String, Value>, Error> {
    if tasks.is_empty() {
        return Ok(HashMap::new());
    }
    let rows = if fields.is_empty() {
        raw_many(db, project, tasks).await?.into_values().collect()
    } else {
        sqlx::query_scalar(include_str!("narrow.sql"))
            .bind(project)
            .bind(tasks)
            .bind(stored_keys(fields))
            .fetch_all(&mut *db)
            .await?
    };
    let projection = ProjectionFields::from_selected(fields);
    by_id(project_many(db, project, rows, projection).await?, tasks)
}

/// Rows keyed by ticket ID; every one of `tasks` must be present.
pub(crate) fn by_id(rows: Vec<Value>, tasks: &[&str]) -> Result<HashMap<String, Value>, Error> {
    let mut by_id = HashMap::with_capacity(rows.len());
    for row in rows {
        let id = row["id"].as_str().ok_or(Error::Conflict)?.to_owned();
        by_id.insert(id, row);
    }
    if tasks.iter().any(|task| !by_id.contains_key(*task)) {
        return Err(Error::NotFound);
    }
    Ok(by_id)
}

/// The requested keys plus every stored key that a requested derived field reads.
fn stored_keys(fields: &BTreeSet<String>) -> Vec<&str> {
    let projection = ProjectionFields::from_selected(fields);
    let mut keys: BTreeSet<&str> = fields.iter().map(String::as_str).collect();
    keys.insert("id");
    let has = |field: &str| fields.contains(field);
    if has("queue_eligible") || projection.prerequisites {
        keys.extend(QUEUE_INPUTS);
    }
    if projection.prerequisites {
        keys.extend(["readiness", "status_category"]);
    }
    if has("needs_epic") {
        keys.extend(["purged", "epic_id"]);
    }
    if has("body") {
        keys.insert("brief");
    }
    if has("assignee") {
        keys.insert("planned_assignee");
    }
    if projection.tags {
        keys.insert("tag_ids");
    }
    if projection.active_attention {
        keys.extend(["active_attempt_id", "status_category"]);
    }
    if projection.canonical_task_id {
        keys.insert("duplicate_of_task_id");
    }
    if projection.status_reason {
        keys.extend(["status_id", "status_category"]);
    }
    keys.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(fields: &[&str]) -> Vec<String> {
        let selected: BTreeSet<String> = fields.iter().map(|f| (*f).to_owned()).collect();
        stored_keys(&selected)
            .into_iter()
            .map(str::to_owned)
            .collect()
    }

    fn asks(fields: &[&str], key: &str) -> bool {
        keys(fields).iter().any(|stored| stored == key)
    }

    #[test]
    fn narrow_reads_ask_only_for_requested_and_input_keys() {
        assert_eq!(
            keys(&["id", "key", "revision", "title"]),
            ["id", "key", "revision", "title"]
        );
        let compact = ["id", "effective_readiness", "epic_id"];
        for input in ["disposition", "active_verification_request_id", "readiness"] {
            assert!(asks(&compact, input), "{input}");
        }
        assert!(!asks(&compact, "brief") && !asks(&compact, "acceptance"));
        assert!(asks(&["body"], "brief"));
        assert!(asks(&["assignee"], "planned_assignee"));
        assert!(asks(&["tags"], "tag_ids"));
        assert!(asks(&["canonical_task_id"], "duplicate_of_task_id"));
        assert!(asks(&["needs_epic"], "purged"));
        assert!(asks(&["status_reason"], "status_id"));
        assert!(asks(&["active_attention"], "active_attempt_id"));
        assert_eq!(keys(&["risk_notes"]), ["id", "risk_notes"]);
    }
}
