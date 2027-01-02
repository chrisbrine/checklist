use crate::graph::Ids;
use checklist_domain::identity::Permission;
use checklist_store_core::agent_actions::AgentAction;
use checklist_store_native::broker_sessions::fetch_actions;
use checklist_store_projects::{ReadError, triage_deltas::TriageReadCaller};
use serde_json::Value;
use sqlx::PgConnection;

#[derive(sqlx::FromRow)]
pub(crate) struct Ticket {
    pub id: String,
    pub key: String,
    pub revision: i64,
    pub epic_id: Option<String>,
    pub priority: String,
    pub kind: String,
    pub status: String,
    pub readiness: String,
    pub held: bool,
    pub human: bool,
    pub reviewing: bool,
    pub requests: Value,
}

pub(crate) async fn load(
    db: &mut PgConnection,
    project: &str,
    selected: &Ids,
) -> Result<Option<Vec<Ticket>>, ReadError> {
    let inputs: Vec<_> = selected.iter().cloned().collect();
    let mut ids: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT r.source_task_id::text FROM checklist.relations r
         WHERE r.project_id=$1 AND r.target_task_id=ANY($2::text[])
           AND r.relation='depends_on' AND r.state='active' AND COALESCE(r.required,true)
         LIMIT 501",
    )
    .bind(project)
    .bind(&inputs)
    .fetch_all(&mut *db)
    .await?;
    if ids.len() > 500 {
        return Ok(None);
    }
    ids.extend(inputs);
    Ok(Some(
        sqlx::query_as(include_str!("tickets.sql"))
            .bind(project)
            .bind(ids)
            .fetch_all(db)
            .await?,
    ))
}

pub(crate) async fn worker(
    db: &mut PgConnection,
    project: &str,
    caller: TriageReadCaller<'_>,
) -> Result<Option<String>, ReadError> {
    if caller.owner {
        return Ok(None);
    }
    let action = AgentAction {
        method: "work_claim",
        capability: "work_claim",
        role: "worker",
        permission: Permission::Write,
    };
    let grant = fetch_actions(db, caller.session_id, Some(project)).await?;
    if !grant.is_some_and(|live| live.generation == caller.grant_generation && live.permits(action))
    {
        return Ok(None);
    }
    Ok(sqlx::query_scalar(
        "SELECT provider FROM checklist.sessions WHERE id=$1 AND ended_at IS NULL
         AND state IN ('active','connected')",
    )
    .bind(caller.session_id)
    .fetch_optional(db)
    .await?)
}
