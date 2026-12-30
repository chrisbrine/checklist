use super::live_actions::{
    LiveAgentActions, live_agent_actions_all, locked_project_actions, project_actions,
};
use super::*;
use checklist_store_admission::Scope;
use checklist_store_admission::authority::{
    CommandScope, DesignatedProject, designated_request_method,
};
use checklist_store_communication_service::communication::{
    Designation, current_designation, request_designation,
};
use checklist_store_identity::broker::verify_broker_session;

pub(super) const MAX_PROJECTS: i64 = 2048;
// Checklist web reads as many projects as the authorization reads (CL-592).
const _: () = assert!(checklist_domain::identity::BROWSER_PROJECT_LIMIT == MAX_PROJECTS as usize);

pub use checklist_store_core::agent_actions::AgentAction;

pub enum AgentScope {
    Project(i64),
    Designated(Designation, i64),
}

impl AgentScope {
    pub fn bind<'a>(&'a self, project: &'a str, method: &'static str) -> CommandScope<'a> {
        match self {
            Self::Project(grant_generation) => CommandScope::Ordinary(Scope::Project {
                id: project,
                grant_generation: *grant_generation,
            }),
            Self::Designated(designation, home_grant_generation) => {
                CommandScope::Designated(DesignatedProject {
                    id: project,
                    home: &designation.home_project,
                    home_grant_generation: *home_grant_generation,
                    designation_id: designation.id,
                    designation_generation: designation.generation,
                    method,
                })
            }
        }
    }
}

pub async fn project_generation(
    db: &mut PgConnection,
    subject: &CredentialIdentity,
    project: &str,
) -> Result<i64, Error> {
    checklist_store_identity::owner::project_generation(db, subject, project).await
}

pub async fn agent_scope(
    db: &mut PgConnection,
    subject: &CredentialIdentity,
    project: &str,
    action: AgentAction,
) -> Result<AgentScope, Error> {
    verify_broker_session(db, &subject.id, subject.generation, None).await?;
    match project_generation(db, subject, project).await {
        Ok(generation) => return Ok(AgentScope::Project(generation)),
        Err(Error::Unauthorized) => (),
        Err(error) => return Err(error),
    }
    designated_agent_scope(db, subject, project, action).await
}

pub async fn designated_agent_scope(
    db: &mut PgConnection,
    subject: &CredentialIdentity,
    project: &str,
    action: AgentAction,
) -> Result<AgentScope, Error> {
    let capability = designated_action_capability(action).ok_or(Error::Unauthorized)?;
    let (designation, grant) =
        request_designation(db, &subject.id, subject.generation, capability, false)
            .await?
            .filter(|(designation, _)| designation.home_project != project)
            .ok_or(Error::Unauthorized)?;
    Ok(AgentScope::Designated(designation, grant))
}

pub fn designated_action_capability(action: AgentAction) -> Option<&'static str> {
    (designated_request_method(action.method)
        && action.role == "worker"
        && action.capability == action.method
        && action.permission == Permission::Write)
        .then_some(match action.method {
            "message_ack" => "session_inbox",
            method => method,
        })
}

pub async fn check_agent_project(
    db: &mut PgConnection,
    subject: &CredentialIdentity,
    scope: Scope<'_>,
    action: AgentAction,
) -> Result<(), Error> {
    if !matches!(scope, Scope::Project { .. }) {
        return Err(Error::Unauthorized);
    }
    verify_broker_session(db, &subject.id, subject.generation, None).await?;
    check_verified_agent_project(db, subject, scope, action).await
}

/// Check target project grants when `check_access` already verified and locked
/// the caller's broker session in this same transaction.
pub async fn check_verified_agent_project(
    db: &mut PgConnection,
    subject: &CredentialIdentity,
    scope: Scope<'_>,
    action: AgentAction,
) -> Result<(), Error> {
    let Scope::Project {
        id,
        grant_generation,
    } = scope
    else {
        return Err(Error::Unauthorized);
    };
    let live = project_actions(db, &subject.id, id, grant_generation)
        .await?
        .ok_or(Error::Unauthorized)?;
    live.permits(action)
        .then_some(())
        .ok_or(Error::Unauthorized)
}

pub type RoleGrants = (Vec<(String, i64)>, Vec<(&'static str, String)>);

/// Filter preloaded live agent actions across candidate roles in order.
pub fn select_role_grants(
    live: &[LiveAgentActions],
    base: AgentAction,
    roles: &[&'static str],
) -> RoleGrants {
    let (mut permitted, mut selected) = (Vec::new(), Vec::new());
    for &role in roles {
        let action = AgentAction { role, ..base };
        for row in live.iter().filter(|row| row.permits(action)) {
            selected.push((role, row.project.clone()));
            permitted.push((row.project.clone(), row.generation));
        }
    }
    permitted.sort_unstable();
    permitted.dedup();
    (permitted, selected)
}

/// Evaluate multiple roles for an agent whose broker session was already locked by `check_access`.
pub async fn verified_agent_role_grants(
    db: &mut PgConnection,
    issuer: &str,
    project: Option<&str>,
    base: AgentAction,
    roles: &[&'static str],
) -> Result<RoleGrants, Error> {
    let rows = match project {
        Some(id) => locked_project_actions(db, issuer, id)
            .await?
            .into_iter()
            .collect(),
        None => live_agent_actions_all(db, issuer).await?,
    };
    let (permitted, selected) = select_role_grants(&rows, base, roles);
    if project.is_some() && permitted.is_empty() {
        return Err(Error::Unauthorized);
    }
    Ok((permitted, selected))
}

pub async fn role_grants(
    db: &mut PgConnection,
    subject: &CredentialIdentity,
    project: Option<&str>,
    action: AgentAction,
    roles: &[&'static str],
) -> Result<Vec<(String, i64)>, Error> {
    if subject.audience == Audience::Owner {
        return grants(db, subject, project, Some(action)).await;
    }
    Ok(
        verified_agent_role_grants(db, &subject.id, project, action, roles)
            .await?
            .0,
    )
}

async fn browser_owner_grants(
    db: &mut PgConnection,
    project: Option<&str>,
) -> Result<Vec<(String, i64)>, Error> {
    let rows: Vec<(String, i64)> = sqlx::query_as(
        "SELECT id::text, 1::bigint FROM checklist.projects
         WHERE ($1::text IS NULL OR id=$1) ORDER BY id LIMIT $2",
    )
    .bind(project)
    .bind(MAX_PROJECTS + 1)
    .fetch_all(&mut *db)
    .await?;
    if rows.len() > MAX_PROJECTS as usize {
        return Err(Error::Conflict);
    }
    if project.is_some() && rows.is_empty() {
        return Err(Error::Unauthorized);
    }
    Ok(rows)
}

pub async fn grants(
    db: &mut PgConnection,
    subject: &CredentialIdentity,
    project: Option<&str>,
    action: Option<AgentAction>,
) -> Result<Vec<(String, i64)>, Error> {
    if subject.is_browser_owner() {
        return browser_owner_grants(db, project).await;
    }
    let candidates: Vec<(String, i64)> = sqlx::query_as(
        "SELECT project_id::text,generation::bigint FROM checklist.project_grants
         WHERE issuer_id=$1 AND revoked_at IS NULL AND ($2::text IS NULL OR project_id=$2)
         ORDER BY project_id LIMIT $3",
    )
    .bind(&subject.id)
    .bind(project)
    .bind(MAX_PROJECTS + 1)
    .fetch_all(&mut *db)
    .await?;
    if candidates.len() > MAX_PROJECTS as usize {
        return Err(Error::Conflict);
    }
    if subject.audience == Audience::Owner {
        if project.is_some() && candidates.is_empty() {
            return Err(Error::Unauthorized);
        }
        return Ok(candidates);
    }
    let action = action.ok_or(Error::Unauthorized)?;
    if let Some(id) = project {
        let Some((_, generation)) = candidates.into_iter().next() else {
            return Err(Error::Unauthorized);
        };
        let scope = Scope::Project {
            id,
            grant_generation: generation,
        };
        check_agent_project(db, subject, scope, action).await?;
        return Ok(vec![(id.to_owned(), generation)]);
    }
    filter_agent_grants(db, subject, candidates, action).await
}

/// Authorize an agent's own store-scoped (`project_id IS NULL`) `integration_check_start`
/// receipt or operation read, returning live coverage facts (`CL-938`).
pub async fn agent_store_check_scope(
    db: &mut PgConnection,
    subject: &CredentialIdentity,
    method: &str,
    action: AgentAction,
) -> Result<(Vec<(String, i64)>, Option<(Uuid, i64)>), Error> {
    if subject.audience != Audience::Agent
        || method != "integration_check_start"
        || action.method != method
    {
        return Err(Error::Unauthorized);
    }
    verify_broker_session(db, &subject.id, subject.generation, None).await?;
    if let Some(d) = current_designation(db, subject)
        .await
        .map_err(|_| Error::Unauthorized)?
    {
        return Ok((Vec::new(), Some((d.id, d.generation))));
    }
    let mut allowed = Vec::new();
    for (pid, g) in grants(db, subject, None, Some(action)).await? {
        if checklist_store_projects::project(db, &pid)
            .await
            .is_ok_and(|p| p["archived"] != true && p["policy"]["agent_rule_changes"] == "allowed")
        {
            allowed.push((pid, g));
        }
    }
    (!allowed.is_empty())
        .then_some((allowed, None))
        .ok_or(Error::Unauthorized)
}

async fn filter_agent_grants(
    db: &mut PgConnection,
    subject: &CredentialIdentity,
    candidates: Vec<(String, i64)>,
    action: AgentAction,
) -> Result<Vec<(String, i64)>, Error> {
    if candidates.is_empty() {
        return Ok(Vec::new());
    }
    match checklist_store_identity::broker::verify_broker_session(
        db,
        &subject.id,
        subject.generation,
        None,
    )
    .await
    {
        Ok(_) => (),
        Err(Error::Unauthorized) => return Ok(Vec::new()),
        Err(error) => return Err(error),
    }
    let live: std::collections::HashMap<_, _> =
        super::live_actions::live_agent_actions_all(db, &subject.id)
            .await?
            .into_iter()
            .map(|row| (row.project.clone(), row))
            .collect();
    Ok(candidates
        .into_iter()
        .filter(|(id, generation)| {
            live.get(id)
                .is_some_and(|row| row.generation == *generation && row.permits(action))
        })
        .collect())
}
