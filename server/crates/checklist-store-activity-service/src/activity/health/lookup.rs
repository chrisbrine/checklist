use super::{Ticket, ticket};
use checklist_store_core::Error;
use checklist_store_projects::{
    ReadError,
    keys::{KeyKind, resolve_id},
};
use serde_json::json;
use sqlx::PgConnection;

pub(super) async fn resolve_and_load(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    write: bool,
) -> Result<(String, Ticket), ReadError> {
    let task_id = resolve_id(db, project, KeyKind::Task, "task_id", task).await?;
    let row = ticket(db, project, &task_id, write)
        .await
        .map_err(|e| match e {
            Error::NotFound => ReadError::Rule("NOT_FOUND", json!({"field": "task_id"})),
            other => other.into(),
        })?;
    Ok((task_id, row))
}
