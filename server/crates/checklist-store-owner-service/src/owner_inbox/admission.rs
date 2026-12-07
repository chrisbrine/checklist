use super::WorkspaceSnapshot;
use checklist_domain::identity::identifier_valid;
use checklist_store_core::{AuthError, Error};
use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceAdmissionQuery {
    surface: String,
    project_id: Option<String>,
}

pub async fn workspace_admission(
    snapshot: WorkspaceSnapshot,
    query: &WorkspaceAdmissionQuery,
) -> Result<Value, AuthError> {
    let project = query.project_id.as_deref();
    if query.surface != "admission" || project.is_some_and(|id| !identifier_valid(id)) {
        return Err(Error::InvalidInput.into());
    }
    if project.is_some_and(|id| !snapshot.projects.iter().any(|allowed| allowed == id)) {
        return Err(Error::Unauthorized.into());
    }
    let mut db = snapshot.db;
    let projection = sqlx::query_scalar(include_str!("admission.sql"))
        .bind(&snapshot.subject.principal)
        .bind(&snapshot.subject.id)
        .bind(snapshot.identity.incarnation)
        .bind(&snapshot.projects)
        .bind(project)
        .bind(snapshot.writable)
        .fetch_one(&mut *db)
        .await
        .map_err(Error::from)?;
    db.commit().await.map_err(Error::from)?;
    Ok(projection)
}
