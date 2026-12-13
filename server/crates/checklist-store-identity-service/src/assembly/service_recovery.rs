use checklist_store_core::Error;
use checklist_store_projects::Actor;
use serde_json::{Value, json};
use sqlx::PgConnection;

/// Summarize the most recent verified closure within the caller's current scope.
pub async fn recovery(
    db: &mut PgConnection,
    project: &str,
    actor: &Actor,
    triage: &Value,
) -> Result<Vec<Value>, Error> {
    let orchestration = if triage["orchestration_connection"] == "recovery_required" {
        json!([triage])
    } else {
        json!([])
    };
    Ok(sqlx::query_scalar(include_str!("service_recovery.sql"))
        .bind(project)
        .bind(&actor.issuer)
        .bind(actor.generation)
        .bind(orchestration)
        .fetch_all(db)
        .await?)
}
