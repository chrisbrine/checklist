//! Role and capability selection for authenticated read snapshots.
#[path = "live_actions_sql.rs"]
mod sql;

use super::{AgentAction, Audience, CredentialIdentity, Error, PgConnection, grants};
use checklist_store_core::agent_actions::workflow_action;
pub use checklist_store_core::agent_actions::{LiveAgentActions, read_action};
pub use sql::describe_session_proof;
use sql::{fetch_actions, fetch_actions_with_primary};

/// Read the capability intersection after validating the live broker binding
/// in this same transaction.
pub async fn live_agent_actions(
    db: &mut PgConnection,
    issuer: &str,
    project: Option<&str>,
) -> Result<Option<LiveAgentActions>, Error> {
    fetch_actions(db, issuer, project).await
}

pub(super) async fn project_actions(
    db: &mut PgConnection,
    issuer: &str,
    project: &str,
    generation: i64,
) -> Result<Option<LiveAgentActions>, Error> {
    let locked = sqlx::query(include_str!("project_actions_lock.sql"))
        .bind(issuer)
        .bind(project)
        .bind(generation)
        .fetch_optional(&mut *db)
        .await?;
    if locked.is_none() {
        return Ok(None);
    }
    fetch_actions(db, issuer, Some(project)).await
}

/// Read the live broker capability intersection for every accessible project,
/// together with the session's primary project identifier when present.
pub async fn live_agent_actions_with_primary(
    db: &mut PgConnection,
    issuer: &str,
) -> Result<(Option<String>, Vec<LiveAgentActions>), Error> {
    fetch_actions_with_primary(db, issuer).await
}

/// Read the live broker capability intersection for every accessible project.
pub async fn live_agent_actions_all(
    db: &mut PgConnection,
    issuer: &str,
) -> Result<Vec<LiveAgentActions>, Error> {
    Ok(fetch_actions_with_primary(db, issuer).await?.1)
}

async fn authorize_project_read(
    db: &mut PgConnection,
    subject: &CredentialIdentity,
    project: &str,
    method: &'static str,
    roles: &[&'static str],
) -> Result<(), Error> {
    if subject.audience == Audience::Owner {
        grants(db, subject, Some(project), None).await?;
        return Ok(());
    }
    let live = live_agent_actions(db, &subject.id, Some(project)).await?;
    let permitted = live.is_some_and(|live| {
        roles.iter().any(|&role| {
            live.permits(AgentAction {
                role,
                ..read_action(method)
            })
        })
    });
    if !permitted {
        return Err(Error::Unauthorized);
    }
    Ok(())
}

pub async fn authorize_session_list(
    db: &mut PgConnection,
    subject: &CredentialIdentity,
    project: &str,
) -> Result<(), Error> {
    authorize_project_read(
        db,
        subject,
        project,
        "session_list",
        &["worker", "reviewer", "orchestrator"],
    )
    .await
}

pub async fn authorize_deliveries(
    db: &mut PgConnection,
    subject: &CredentialIdentity,
    project: &str,
) -> Result<(), Error> {
    authorize_project_read(
        db,
        subject,
        project,
        "message_delivery_list",
        &["worker", "reviewer"],
    )
    .await
}

// Discovery and archive preparation are advisory. The projection chooses and
// checks the live role again in its own scoped snapshot before reading data.
pub async fn workflow_grant(
    db: &mut PgConnection,
    subject: &CredentialIdentity,
    project: &str,
    method: &'static str,
) -> Result<Option<AgentAction>, Error> {
    if subject.audience == Audience::Owner {
        grants(db, subject, Some(project), None).await?;
        return Ok(None);
    }
    let generation = super::authorization::project_generation(db, subject, project).await?;
    let live = project_actions(db, &subject.id, project, generation)
        .await?
        .ok_or(Error::Unauthorized)?;
    let action = workflow_action(&live, method).ok_or(Error::Unauthorized)?;
    Ok(Some(action))
}
