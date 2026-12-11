//! Scoped identity read and durable receipt composition.

pub mod assembly;

/// Snapshot and cursor types for credential-bound resource projections.
pub mod activity {
    pub use checklist_store_activity_service::activity::{
        ActivityRequest, ActivitySubject, AuthorizeActivity, Coverage, Cursor, CursorKey,
        prepare_covered_bootstrap,
    };
    use checklist_store_core::Error;
    use serde_json::{Value, json};
    use sqlx::PgConnection;

    pub async fn workspace_projects(
        db: &mut PgConnection,
        projects: Vec<&str>,
    ) -> Result<Value, Error> {
        let rows: Vec<Value> = sqlx::query_scalar(
            "SELECT jsonb_build_object('id',id,'project_id',id,'name',name,'revision',revision,
             'key_prefix',key_prefix,'archived',archived,'context_revision',context_revision)
         FROM checklist.projects WHERE id::text=ANY($1) AND NOT archived ORDER BY storage_order",
        )
        .bind(projects)
        .fetch_all(db)
        .await?;
        Ok(json!({"projects":rows}))
    }
}
