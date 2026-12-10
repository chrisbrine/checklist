use checklist_store_core::Error;
use checklist_store_projects::{
    ReadError,
    keys::{KeyKind, resolve_id},
};
use serde_json::{Value, json};
use sqlx::PgConnection;

pub(super) async fn resolve_and_subject(
    db: &mut PgConnection,
    mode: &str,
    project: &str,
    id: &str,
    coverage: &super::Coverage,
) -> Result<(String, Value, Option<i64>), ReadError> {
    let resolved = resolve_history_subject(db, mode, project, id).await?;
    let actual = resolved.unwrap_or_else(|| id.to_owned());
    let (subject, revision) = super::subject(db, mode, project, &actual, coverage)
        .await
        .map_err(|error| {
            if matches!(error, Error::NotFound) && mode == "task" {
                ReadError::Rule("NOT_FOUND", json!({"field": "task_id"}))
            } else {
                error.into()
            }
        })?;
    Ok((actual, subject, revision))
}

async fn resolve_history_subject(
    db: &mut PgConnection,
    mode: &str,
    project: &str,
    id: &str,
) -> Result<Option<String>, ReadError> {
    let (kind, field) = match mode {
        "task" => (KeyKind::Task, "task_id"),
        "triage" => (KeyKind::Triage, "triage_id"),
        "epic" => (KeyKind::Epic, "epic_id"),
        _ => return Ok(None),
    };
    Ok(Some(resolve_id(db, project, kind, field, id).await?))
}
