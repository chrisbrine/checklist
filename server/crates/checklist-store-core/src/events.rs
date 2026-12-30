//! Shared event draft type and event fence counter helper sunk from `checklist-store-events`.

use crate::Error;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeMap;
use uuid::Uuid;

pub const EPIC_DELETED: &str = "epic_deleted";

pub struct EventDraft {
    pub id: Uuid,
    pub project_id: Option<String>,
    pub entity_id: Option<String>,
    pub actor: String,
    pub kind: String,
    pub entity_kind: Option<String>,
    pub entity_revision: Option<i64>,
    pub visibility: String,
    pub visibility_key: Option<String>,
    pub owner_proof_id: Option<Uuid>,
    pub payload: Value,
}

impl EventDraft {
    /// A managed original stops being readable at admission, before the sweep.
    pub fn object_removal(project: &str, object: Uuid) -> Self {
        Self {
            id: Uuid::new_v4(),
            project_id: Some(project.to_owned()),
            entity_id: Some(object.to_string()),
            entity_kind: Some("object".into()),
            entity_revision: None,
            actor: "system".into(),
            kind: "object_removal_admitted".into(),
            visibility: "owner".into(),
            visibility_key: None,
            owner_proof_id: None,
            payload: json!({}),
        }
    }
}

/// Decrement retained event counts after deleting events for one project (e.g. Epic deletion),
/// while keeping sequence watermarks monotonic so deleted history never revives stale cursors.
pub async fn decrement_event_counts(
    db: &mut PgConnection,
    project: &str,
    deleted_kinds: &[Option<String>],
) -> Result<(), Error> {
    let total = i64::try_from(deleted_kinds.len()).map_err(|_| Error::InvalidInput)?;
    if total == 0 {
        return Ok(());
    }
    let mut counts: BTreeMap<&str, i64> = BTreeMap::new();
    counts.insert("", total);
    for kind in deleted_kinds.iter().flatten() {
        if !kind.is_empty() {
            *counts.entry(kind.as_str()).or_insert(0) += 1;
        }
    }
    let families: Vec<&str> = counts.keys().copied().collect();
    let deltas: Vec<i64> = counts.values().copied().collect();
    sqlx::query(
        "UPDATE checklist.event_fence_counters c
         SET event_count = GREATEST(c.event_count - d.delta, 0)
         FROM unnest($2::text[], $3::bigint[]) AS d(family, delta)
         WHERE c.project_id = $1 AND c.family = d.family COLLATE \"C\"",
    )
    .bind(project)
    .bind(&families)
    .bind(&deltas)
    .execute(db)
    .await?;
    Ok(())
}
