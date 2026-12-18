//! The Epic proof of each imported source record or event: the Epics its complete
//! body names, and whether the source could prove it at all.

use super::target::{Target, WriteQuery as _};
use crate::importer::{Result, bundle::Line};
use checklist_move_json::frame::literal_reference;

pub(super) async fn epic_proof(
    db: &mut Target<'_>,
    kind: &str,
    id: &str,
    project: Option<&str>,
    row: &Line,
    payload: &serde_json::Value,
) -> Result<()> {
    let reason = unproven(row, payload);
    epic_references(db, (kind, id, project), reason, payload).await
}

/// Why the source could not prove this record or event, if it could not.
pub(super) fn unproven<'a>(row: &'a Line, payload: &serde_json::Value) -> Option<&'a str> {
    if payload["status_only"] == true {
        return Some("invalid_payload");
    }
    row.source_epic_payload
        .as_str()
        .filter(|state| *state != "valid")
}

/// Record `reason` as unproven and index every Epic that `payload` names.
pub(super) async fn epic_references(
    db: &mut Target<'_>,
    (kind, id, project): (&str, &str, Option<&str>),
    reason: Option<&str>,
    payload: &serde_json::Value,
) -> Result<()> {
    let mut pending = vec![payload];
    let mut candidates = Vec::new();
    while let Some(part) = pending.pop() {
        match part {
            serde_json::Value::Array(items) => pending.extend(items),
            serde_json::Value::Object(fields) => {
                pending.extend(fields.values());
                candidates.extend(
                    fields
                        .keys()
                        .map(String::as_str)
                        .filter(|s| literal_reference(s)),
                );
            }
            serde_json::Value::String(text) if literal_reference(text) => candidates.push(text),
            _ => {}
        }
    }
    if let Some(reason) = reason {
        sqlx::query(include_str!(
            "../statements/epic_proof_insert_epic_unproven_sources.sql"
        ))
        .bind(kind)
        .bind(id)
        .bind(project)
        .bind(reason)
        .write(db)
        .await?;
    }
    if !candidates.is_empty() {
        sqlx::query(include_str!(
            "../statements/epic_proof_insert_epic_incoming_refs.sql"
        ))
        .bind(kind)
        .bind(id)
        .bind(project)
        .bind(&candidates)
        .write(db)
        .await?;
    }
    Ok(())
}
