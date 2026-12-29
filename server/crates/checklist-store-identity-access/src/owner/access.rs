use super::*;
use checklist_store_identity_service::assembly::authorization as service;

pub async fn project_generation(
    db: &mut PgConnection,
    subject: &Subject,
    project: &str,
) -> Result<i64, Error> {
    service::project_generation(db, &credential_identity(subject), project).await
}

/// Read-only snapshot variant of `project_generation` (omits `FOR SHARE` for `Lane::Snapshot`).
pub async fn snapshot_owner_grant_generation(
    db: &mut PgConnection,
    project: &str,
    issuer: &str,
) -> Result<i64, Error> {
    if checklist_store_core::current_browser_owner().is_some() {
        return sqlx::query_scalar("SELECT 1::bigint FROM checklist.projects WHERE id=$1")
            .bind(project)
            .fetch_optional(db)
            .await?
            .ok_or(Error::Unauthorized);
    }
    sqlx::query_scalar(
        "SELECT generation::bigint FROM checklist.project_grants
         WHERE project_id=$1 AND issuer_id=$2 AND revoked_at IS NULL",
    )
    .bind(project)
    .bind(issuer)
    .fetch_optional(db)
    .await?
    .ok_or(Error::Unauthorized)
}
pub async fn agent_scope(
    db: &mut PgConnection,
    subject: &Subject,
    project: &str,
    action: AgentAction,
) -> Result<AgentScope, Error> {
    service::agent_scope(db, &credential_identity(subject), project, action).await
}
#[cfg(test)]
pub(super) fn designated_action_capability(action: AgentAction) -> Option<&'static str> {
    service::designated_action_capability(action)
}
pub async fn check_agent_project(
    db: &mut PgConnection,
    subject: &Subject,
    scope: Scope<'_>,
    action: AgentAction,
) -> Result<(), Error> {
    service::check_agent_project(db, &credential_identity(subject), scope, action).await
}
pub async fn check_verified_agent_project(
    db: &mut PgConnection,
    subject: &Subject,
    scope: Scope<'_>,
    action: AgentAction,
) -> Result<(), Error> {
    service::check_verified_agent_project(db, &credential_identity(subject), scope, action).await
}
