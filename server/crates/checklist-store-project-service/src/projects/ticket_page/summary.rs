use checklist_store_core::Error;
use checklist_store_tickets::projection;
use serde_json::{Value, json};
use sqlx::PgConnection;

const FIELDS: &[&str] = &[
    "id",
    "project_id",
    "key",
    "title",
    "revision",
    "status_id",
    "status_name",
    "status_category",
    "status_reason",
    "priority",
    "kind",
    "readiness",
    "tags",
    "epic_id",
    "triage_id",
    "triage_name",
    "triage_entered_at",
    "planned_assignee",
    "assignee_display",
    "holder_display",
    "orchestrator_display",
    "active_attention",
    "work_health",
    "prerequisite_blockers",
    "note_count",
    "attachment_count",
    "request_count",
    "created_at",
    "updated_at",
    "closed_at",
    "order",
    "archived",
    "trashed",
];

pub(super) async fn read(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    owner: bool,
) -> Result<Value, Error> {
    let raw: Value = sqlx::query_scalar(include_str!("summary.sql"))
        .bind(project)
        .bind(task)
        .bind(owner)
        .fetch_optional(&mut *db)
        .await?
        .ok_or(Error::NotFound)?;
    compact(projection(db, project, raw).await?)
}

fn compact(mut row: Value) -> Result<Value, Error> {
    let fields = row.as_object_mut().ok_or(Error::Conflict)?;
    fields.retain(|key, value| {
        FIELDS.contains(&key.as_str())
            && (key != "status_reason" || value.is_string() || value.is_object())
    });
    if let Some(tags) = fields.get_mut("tags").and_then(Value::as_array_mut) {
        for tag in tags.iter_mut().filter_map(Value::as_object_mut) {
            tag.retain(|key, _| matches!(key.as_str(), "id" | "name" | "color"));
        }
    }
    if let Some(reason) = fields
        .get_mut("status_reason")
        .and_then(Value::as_object_mut)
    {
        reason.retain(|key, value| matches!(key.as_str(), "text" | "reason") && value.is_string());
    }
    if let Some(blockers) = fields
        .get_mut("prerequisite_blockers")
        .and_then(Value::as_array_mut)
        && let Some(blocker) = blockers.first_mut()
    {
        *blocker = json!({"required":true,"satisfied":false});
        blockers.truncate(1);
    }
    Ok(row)
}

#[cfg(test)]
mod tests;
