//! Freeze the managed original named by an admitted request or submission.

use checklist_store_core::Error;
use serde_json::Value;
use sqlx::PgConnection;

pub async fn capture(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    references: &Value,
) -> Result<Vec<Value>, Error> {
    if references.as_array().is_none_or(Vec::is_empty) {
        return Ok(Vec::new());
    }
    Ok(sqlx::query_scalar(include_str!("inspection_snapshot.sql"))
        .bind(project)
        .bind(task)
        .bind(references)
        .fetch_all(db)
        .await?)
}
