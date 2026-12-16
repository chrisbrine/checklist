use super::*;
use checklist_store_identity_service::assembly::authorization as service;

pub async fn project_generation(
    db: &mut PgConnection,
    subject: &Subject,
    project: &str,
) -> Result<i64, Error> {
    service::project_generation(db, &credential_identity(subject), project).await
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
