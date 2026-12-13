//! CL-585: agents create projects without owner proof and keep access to them.

use super::*;

/// Agents stop creating at half the 2,048-project grant ceiling of the
/// authorization reads, so a runaway loop cannot break owner or agent access.
const AGENT_PROJECT_LIMIT: i64 = 1024;

/// A container machine without `all_projects` reaches a project only through
/// a workspace grant for it. Give the creator's machine a project-only grant
/// (no folder behind it) with the creator's binding scope and capabilities.
/// The grant carries the creator's effective home capabilities (its persisted
/// session grant, workspace and machine grant), so no session gains more there.
const GRANT_CREATOR_MACHINE: &str = "WITH home AS (
    SELECT b.machine_id, b.binding_scope, checklist.capability_intersection(
        checklist.capability_intersection(a.agent, a.workspace), a.machine) AS capabilities
    FROM checklist.broker_primary(NULL,$1) b
    JOIN checklist.broker_project_access($1,b.project_id) a ON a.workspace_id=b.workspace_id
    WHERE checklist.container_scope(b.binding_scope) AND NOT b.all_projects AND a.permission='write'
), workspace AS (
    INSERT INTO checklist.workspace_grants
        (id,project_id,machine_id,revision,root_ref,root_fingerprint,binding_scope,permission)
    SELECT 'agent-project:'||$2||':'||h.machine_id,$2,h.machine_id,1,'agent-project:'||$2,
        sha256(convert_to('checklist-agent-project-v1|'||$2||'|'||h.machine_id,'UTF8')),
        h.binding_scope,'write'
    FROM home h ON CONFLICT DO NOTHING
    RETURNING id,machine_id
), capabilities AS (
    INSERT INTO checklist.identity_workspace_capabilities(workspace_id,capabilities)
    SELECT w.id,h.capabilities FROM workspace w CROSS JOIN home h
)
INSERT INTO checklist.project_grants(project_id,issuer_id,generation,workspace_id,capabilities)
SELECT $2,w.machine_id,1,w.id,h.capabilities FROM workspace w CROSS JOIN home h
ON CONFLICT (project_id,issuer_id) DO NOTHING
RETURNING issuer_id";

/// An unarchived project with this name and key prefix that a session of the
/// caller's machine created before creator access existed: the machine never
/// held a grant for it, live or revoked. A repeated create by a container caller
/// that receives the machine grant adopts it. A grant the owner revoked rules
/// adoption out, so the project stays unreachable.
const OWN_ORPHAN: &str = "SELECT p.id::text FROM checklist.projects p
    JOIN checklist.events e ON e.project_id=p.id AND e.kind='project_created' AND e.owner_proof_id IS NULL
    JOIN checklist.sessions creator ON creator.id=e.actor
    JOIN checklist.sessions caller ON caller.id=$3 AND caller.machine_id=creator.machine_id
    WHERE p.name=$1 AND p.key_prefix=$2 AND NOT p.archived
      AND EXISTS (SELECT FROM checklist.broker_primary(NULL,$3) b
                  WHERE checklist.container_scope(b.binding_scope) AND NOT b.all_projects)
      AND NOT EXISTS (SELECT FROM checklist.workspace_grants w
                      WHERE w.project_id=p.id AND w.machine_id=caller.machine_id)
      AND NOT EXISTS (SELECT FROM checklist.project_grants g
                      WHERE g.project_id=p.id AND g.issuer_id IN (caller.machine_id,caller.id))
    ORDER BY p.created_at LIMIT 1";

/// Create a project for an agent session admitted under its own project grant.
pub(super) async fn create_by_agent(
    db: &mut PgConnection,
    args: &Value,
    effects: &mut Effects<'_>,
) -> CommandResult {
    check_project_limit(db).await?;
    let session = effects.actor.issuer.clone();
    let (mut created, adopted) = adopt_or_create(db, args, effects, &session).await?;
    let id = created["id"].as_str().ok_or(Error::Conflict)?.to_owned();
    grant_creator_machine(db, &session, &id).await?;
    let access = caller_writes(db, &session, &id).await?;
    // Never disclose an existing project to a caller that cannot write it.
    if adopted && !access {
        return Err(Fault::code("FORBIDDEN"));
    }
    created["caller_access"] = json!(access);
    Ok(created)
}

/// Serialize with other creations, then refuse at the agent project ceiling.
async fn check_project_limit(db: &mut PgConnection) -> Result<(), Fault> {
    sqlx::query("SELECT checklist.lock_container_project_grants()")
        .execute(&mut *db)
        .await?;
    let projects: i64 = sqlx::query_scalar("SELECT count(*) FROM checklist.projects")
        .fetch_one(&mut *db)
        .await?;
    if projects >= AGENT_PROJECT_LIMIT {
        let details = json!({"limit":AGENT_PROJECT_LIMIT,"projects":projects});
        return Err(Fault::Rule("PROJECT_LIMIT", details));
    }
    Ok(())
}

/// The machine's own pre-fix project when one qualifies, otherwise a new project.
async fn adopt_or_create(
    db: &mut PgConnection,
    args: &Value,
    effects: &mut Effects<'_>,
    session: &str,
) -> Result<(Value, bool), Fault> {
    if let Some(id) = own_orphan(db, args, session).await? {
        let mut existing = project(db, &id).await?;
        existing["adopted"] = json!(true);
        return Ok((existing, true));
    }
    let created = create_project(db, args, effects, Creator::AgentSession).await?;
    Ok((created, false))
}

async fn own_orphan(
    db: &mut PgConnection,
    args: &Value,
    session: &str,
) -> Result<Option<String>, Fault> {
    // Adoption accepts exactly the input that a create accepts.
    let (name, prefix, _) = create_fields(args)?;
    Ok(sqlx::query_scalar(OWN_ORPHAN)
        .bind(name)
        .bind(prefix)
        .bind(session)
        .fetch_optional(db)
        .await?)
}

async fn grant_creator_machine(
    db: &mut PgConnection,
    session: &str,
    project: &str,
) -> Result<(), Error> {
    let machine: Option<String> = sqlx::query_scalar(GRANT_CREATOR_MACHINE)
        .bind(session)
        .bind(project)
        .fetch_optional(&mut *db)
        .await?;
    if let Some(machine) = machine {
        sqlx::query("SELECT checklist.add_container_session_projects($1,$2,NULL,false)")
            .bind(machine)
            .bind(project)
            .execute(db)
            .await?;
    }
    Ok(())
}

/// The caller holds a live write grant in the project (its capabilities still apply).
async fn caller_writes(db: &mut PgConnection, session: &str, project: &str) -> Result<bool, Error> {
    let query = "SELECT EXISTS(SELECT FROM checklist.broker_project_access($1,$2)
        WHERE permission='write')";
    Ok(sqlx::query_scalar(query)
        .bind(session)
        .bind(project)
        .fetch_one(db)
        .await?)
}
