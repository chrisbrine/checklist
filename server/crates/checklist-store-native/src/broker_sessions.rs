//! Live native broker session reads, moved from `checklist-store-identity-service` (CL-787).
//!
//! `checklist.broker_project_access` checks the session's live broker binding (workspace root,
//! binding scope, machine providers and grants) and returns each project's capability layers,
//! which `LiveAgentActions` intersects. Session rows also show the conversation proof level
//! recorded for the native binding. The caller authenticates the session first.

use checklist_store_core::{Error, agent_actions::LiveAgentActions};
use checklist_store_projects::ReadError;
use serde_json::{Value, json};
use sqlx::PgConnection;

#[derive(sqlx::FromRow)]
struct Grants {
    project: String,
    generation: i64,
    permission: String,
    roles: Value,
    attested: Value,
    owner_capabilities: Option<Value>,
    agent: Value,
    workspace: Value,
    machine: Value,
}

#[derive(sqlx::FromRow)]
struct GrantsWithPrimary {
    primary_project: String,
    #[sqlx(flatten)]
    grants: Grants,
}

fn to_actions(r: Grants) -> LiveAgentActions {
    let caps = [r.attested, r.agent, r.workspace, r.machine];
    LiveAgentActions::from_row(
        r.project,
        r.generation,
        r.permission,
        r.roles,
        caps,
        r.owner_capabilities,
    )
}

pub async fn fetch_locked_project_actions(
    db: &mut PgConnection,
    issuer: &str,
    project: &str,
) -> Result<Option<LiveAgentActions>, Error> {
    let row: Option<Grants> =
        sqlx::query_as(include_str!("broker_sessions/project_actions_lock.sql"))
            .bind(issuer)
            .bind(project)
            .fetch_optional(db)
            .await?;
    Ok(row.map(to_actions))
}

pub async fn fetch_actions(
    db: &mut PgConnection,
    issuer: &str,
    project: Option<&str>,
) -> Result<Option<LiveAgentActions>, Error> {
    let row: Option<Grants> = match project {
        Some(project) => {
            sqlx::query_as(include_str!("broker_sessions/live_actions_project.sql"))
                .bind(issuer)
                .bind(project)
                .fetch_optional(db)
                .await?
        }
        None => {
            sqlx::query_as(include_str!("broker_sessions/live_actions_primary.sql"))
                .bind(issuer)
                .fetch_optional(db)
                .await?
        }
    };
    Ok(row.map(to_actions))
}

pub async fn fetch_actions_with_primary(
    db: &mut PgConnection,
    issuer: &str,
    max_projects: i64,
) -> Result<(Option<String>, Vec<LiveAgentActions>), Error> {
    let rows: Vec<GrantsWithPrimary> =
        sqlx::query_as(include_str!("broker_sessions/live_actions_all.sql"))
            .bind(issuer)
            .bind(max_projects + 1)
            .fetch_all(db)
            .await?;
    if rows.len() > max_projects as usize {
        return Err(Error::Conflict);
    }
    let primary = rows.first().map(|r| r.primary_project.clone());
    Ok((
        primary,
        rows.into_iter().map(|r| to_actions(r.grants)).collect(),
    ))
}

pub async fn describe_session_proof(
    db: &mut PgConnection,
    sessions: &mut [Value],
) -> Result<(), ReadError> {
    if sessions.is_empty() {
        return Ok(());
    }
    let ids: Vec<&str> = sessions
        .iter()
        .map(|s| s["id"].as_str().ok_or(Error::Database(None)))
        .collect::<Result<_, _>>()?;
    let levels: Vec<(Option<String>, Option<String>)> =
        sqlx::query_as(include_str!("broker_sessions/session_proof.sql"))
            .bind(ids)
            .fetch_all(db)
            .await
            .map_err(Error::from)?;
    if levels.len() != sessions.len() {
        return Err(Error::Database(None).into());
    }
    for (session, (level, binding)) in sessions.iter_mut().zip(levels) {
        if let Some(level) = level {
            session["proof_level"] = json!(level);
        }
        if let Some(binding) = binding {
            session["binding"] = json!(binding);
        }
    }
    Ok(())
}
