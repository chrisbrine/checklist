use checklist_store_projects::ReadError;
use serde_json::{Value, json};
use sqlx::PgConnection;

pub async fn session_rows(
    db: &mut PgConnection,
    project: &str,
    task: Option<&str>,
    owner: bool,
) -> Result<Vec<Value>, ReadError> {
    if let Some(task) = task {
        checklist_store_tickets::raw(db, project, task).await?;
    }
    let sessions: Vec<Value> = sqlx::query_scalar(include_str!("session_rows.sql"))
        .bind(project)
        .bind(task)
        .bind(owner)
        .fetch_all(db)
        .await?;
    Ok(sessions)
}

pub fn session_projection(sessions: Vec<Value>) -> Result<Value, ReadError> {
    if sessions.len() > 2048 {
        return Err(ReadError::Rule("RESULT_TOO_LARGE", json!({})));
    }
    Ok(json!({"sessions":sessions}))
}
