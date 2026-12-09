use super::live_actions::implied_by_full;
use super::*;
use checklist_store_admission::Scope;
use checklist_store_admission::authority::{
    CommandScope, DesignatedProject, designated_request_method,
};

const MAX_PROJECTS: i64 = 2048;

/// A route-declared operation. The HTTP/MCP method registry supplies these
/// values. Clients never nominate another capability or role for a route.
#[derive(Clone, Copy)]
pub struct AgentAction {
    pub method: &'static str,
    pub capability: &'static str,
    pub role: &'static str,
    pub permission: Permission,
}

pub enum AgentScope {
    Project(i64),
    Designated(
        checklist_store_communication_service::communication::Designation,
        i64,
    ),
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
    sqlx::query_scalar!(
        r#"SELECT generation::bigint AS "generation!" FROM checklist.project_grants
           WHERE project_id=$1 AND issuer_id=$2 AND revoked_at IS NULL FOR SHARE"#,
        project,
        &subject.id,
    )
    .fetch_optional(db)
    .await?
    .ok_or(Error::Unauthorized)
}

pub async fn agent_scope(
    db: &mut PgConnection,
    subject: &CredentialIdentity,
    project: &str,
    action: AgentAction,
) -> Result<AgentScope, Error> {
    match project_generation(db, subject, project).await {
        Ok(generation) => return Ok(AgentScope::Project(generation)),
        Err(Error::Unauthorized) => (),
        Err(error) => return Err(error),
    }
    let capability = designated_action_capability(action).ok_or(Error::Unauthorized)?;
    let (designation, grant) =
        checklist_store_communication_service::communication::request_designation(
            db,
            &subject.id,
            subject.generation,
            capability,
            false,
        )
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
    let Scope::Project {
        id,
        grant_generation,
    } = scope
    else {
        return Err(Error::Unauthorized);
    };
    let binding = checklist_store_identity::broker::verify_broker_session(
        db,
        &subject.id,
        subject.generation,
        None,
    )
    .await?;
    let attested = binding.roles.contains(action.role);
    // A full worker session acts with its worker grants in every role.
    let full_role = implied_by_full(action.role) && binding.roles.contains("worker");
    if !attested && !full_role {
        return Err(Error::Unauthorized);
    }
    // The machine ceiling covers all approved workspaces. The session's own
    // attestation and grants enforce the requested role.
    let permission = sqlx::query_scalar::<_, String>(
        r#"SELECT w.permission
         FROM checklist.project_grants g
         JOIN checklist.workspace_grants w ON w.id=g.workspace_id AND w.project_id=g.project_id
         JOIN checklist.identity_workspace_capabilities a ON a.workspace_id=w.id
         JOIN checklist.project_grants m ON m.project_id=w.project_id AND m.issuer_id=w.machine_id
         JOIN checklist.identity_broker_sessions b ON b.session_id=g.issuer_id AND b.workspace_id=w.id
         WHERE g.project_id=$1 AND g.issuer_id=$2 AND g.generation=$3 AND g.workspace_id=$4
           AND g.revoked_at IS NULL AND w.revoked_at IS NULL AND m.revoked_at IS NULL
           AND (($7 AND checklist.broker_capability_allows(b.attestation->'capabilities',b.owner_capabilities,$5,$6)
                AND checklist.capability_allows(g.capabilities,$5,$6)
                AND checklist.capability_allows(a.capabilities,$5,$6))
             OR ($8 AND $5<>'full'
                AND COALESCE(b.owner_capabilities,b.attestation->'capabilities')='["full"]'::jsonb
                AND g.capabilities='["full"]'::jsonb AND a.capabilities='["full"]'::jsonb))
           AND checklist.capability_allows(m.capabilities,$5,true)
         FOR SHARE OF g,w,a,m,b"#,
    )
    .bind(id)
    .bind(&subject.id)
    .bind(grant_generation)
    .bind(&binding.workspace_id)
    .bind(action.capability)
    .bind(action.role == "worker")
    .bind(attested)
    .bind(full_role)
    .fetch_optional(db)
    .await?
    .ok_or(Error::Unauthorized)?;
    if !checklist_store_identity::broker::workspace_permits(&permission, action.permission) {
        return Err(Error::Unauthorized);
    }
    Ok(())
}
pub async fn grants(
    db: &mut PgConnection,
    subject: &CredentialIdentity,
    project: Option<&str>,
    action: Option<AgentAction>,
) -> Result<Vec<(String, i64)>, Error> {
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
    let mut permitted = Vec::new();
    for (id, generation) in candidates {
        match check_agent_project(
            db,
            subject,
            Scope::Project {
                id: &id,
                grant_generation: generation,
            },
            action,
        )
        .await
        {
            Ok(()) => permitted.push((id, generation)),
            Err(Error::Unauthorized) if project.is_none() => (),
            Err(error) => return Err(error),
        }
    }
    if project.is_some() && permitted.is_empty() {
        return Err(Error::Unauthorized);
    }
    Ok(permitted)
}
