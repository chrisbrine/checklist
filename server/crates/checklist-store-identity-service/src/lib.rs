//! Scoped identity read and durable receipt composition.

pub mod assembly;

/// Snapshot and cursor types for credential-bound resource projections.
pub mod activity {
    use checklist_domain::identity::Audience;
    use checklist_store_activity_service::activity::mint_changes_continuation;
    pub use checklist_store_activity_service::activity::{
        ActivityRequest, ActivitySubject, AuthorizeActivity, ChangesCursorOrigin,
        ChangesScopeTarget, Coverage, Cursor, CursorKey, prepare_covered_bootstrap,
    };
    use checklist_store_core::Error;
    use checklist_store_projects::ReadError;
    use serde_json::{Value, json};
    use sqlx::PgConnection;

    pub async fn mint_scoped_changes_continuation(
        ctx: &crate::assembly::ReadContext<'_>,
        db: &mut PgConnection,
        (access, aud): (&str, Audience),
        key: &CursorKey,
        (target, origin): (ChangesScopeTarget<'_>, ChangesCursorOrigin),
    ) -> Result<Value, ReadError> {
        let project = match target {
            ChangesScopeTarget::Task { project_id, .. }
            | ChangesScopeTarget::Triage { project_id, .. } => Some(project_id),
            ChangesScopeTarget::MyWork { project_id, .. } => project_id,
        };
        let req = ActivityRequest {
            method: "changes_list",
            project,
        };
        let cov = match ctx.authorize_activity(db, access, aud, req).await {
            Ok(c) if aud == Audience::Owner || !c.project_ids().is_empty() => Some(c),
            Ok(_) | Err(Error::Unauthorized) => None,
            Err(e) => return Err(e.into()),
        };
        mint_changes_continuation(
            db,
            cov.as_ref(),
            ctx.primary.identity(),
            key,
            target,
            origin,
        )
        .await
    }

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
