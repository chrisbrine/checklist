use checklist_store_core::{Error, lock_project_work};
use serde_json::Value;
use sqlx::PgConnection;

pub async fn project(db: &mut PgConnection, id: &str) -> Result<Value, Error> {
    sqlx::query_scalar("SELECT to_jsonb(p) FROM checklist.projects p WHERE id=$1")
        .bind(id)
        .fetch_optional(db)
        .await?
        .ok_or(Error::NotFound)
}

/// All structural writers share the existing Epic reference fence, including
/// event-only writers. Acquire it before the project-work row, as 3A does.
pub async fn lock(db: &mut PgConnection, project: &str) -> Result<(), Error> {
    sqlx::query("SELECT singleton FROM checklist.epic_reference_fence WHERE singleton FOR UPDATE")
        .fetch_one(&mut *db)
        .await?;
    lock_project_work(db, project).await
}

pub async fn digest(
    db: &mut PgConnection,
    project: &str,
    import_event: Option<&str>,
) -> Result<String, Error> {
    Ok(sqlx::query_scalar(include_str!("destination.sql"))
        .bind(project)
        .bind(import_event)
        .fetch_one(db)
        .await?)
}

pub async fn audit_exists(
    db: &mut PgConnection,
    project: &str,
    import_event: &str,
    receipt: &str,
) -> Result<bool, Error> {
    Ok(sqlx::query_scalar(include_str!("audit_exists.sql"))
        .bind(project)
        .bind(import_event)
        .bind(receipt)
        .fetch_one(db)
        .await?)
}
