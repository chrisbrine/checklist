//! Role and capability selection for authenticated read snapshots.
#[path = "live_actions_sql.rs"]
mod sql;

use super::{
    AgentAction, Audience, CredentialIdentity, Error, Permission, PgConnection, Value, grants,
};
use checklist_domain::identity::{CODEX_HANDOFF_REPORT_CAPABILITY, FULL_AGENT_CAPABILITY};
use checklist_store_identity::broker::workspace_permits;
pub use sql::describe_session_proof;
use sql::{fetch_actions, fetch_actions_with_primary};

#[derive(Clone, Eq, PartialEq)]
pub struct LiveAgentActions {
    pub project: String,
    pub generation: i64,
    permission: String,
    roles: Value,
    capabilities: [Value; 4],
    owner_capabilities: Option<Value>,
}

fn contains_capability(values: &Value, name: &str) -> bool {
    values.get(name).is_some()
        || values
            .as_array()
            .is_some_and(|values| values.iter().any(|value| value == name))
}

fn allows(values: &Value, name: &str, worker: bool) -> bool {
    let Some(items) = values.as_array() else {
        return false;
    };
    if name == FULL_AGENT_CAPABILITY {
        return false;
    }
    if items.iter().any(|item| item == FULL_AGENT_CAPABILITY) {
        return worker && items.len() == 1;
    }
    items.iter().any(|item| item == name)
}

/// Owner decision, 6 December 2026: a `full` grant covers every agent role.
/// A worker session whose own grant layers are all exactly `full` therefore
/// also acts as a reviewer and an orchestrator, with the worker's grants.
fn implied_by_full(role: &str) -> bool {
    matches!(role, "reviewer" | "orchestrator")
}

fn is_full(values: &Value) -> bool {
    values
        .as_array()
        .is_some_and(|items| items.len() == 1 && items[0].as_str() == Some(FULL_AGENT_CAPABILITY))
}

impl LiveAgentActions {
    pub(super) fn from_row(
        project: String,
        generation: i64,
        permission: String,
        roles: Value,
        capabilities: [Value; 4],
        owner_capabilities: Option<Value>,
    ) -> Self {
        Self {
            project,
            generation,
            permission,
            roles,
            capabilities,
            owner_capabilities,
        }
    }

    pub fn permits(&self, action: AgentAction) -> bool {
        let [attested, agent, workspace, machine] = &self.capabilities;
        let worker_attested = self
            .owner_capabilities
            .as_ref()
            .filter(|_| action.capability != CODEX_HANDOFF_REPORT_CAPABILITY)
            .unwrap_or(attested);
        // A full worker session acts with its worker grants in every role.
        let full = implied_by_full(action.role)
            && contains_capability(&self.roles, "worker")
            && [worker_attested, agent, workspace].into_iter().all(is_full);
        let worker = action.role == "worker" || full;
        let attested = if worker { worker_attested } else { attested };
        (full || contains_capability(&self.roles, action.role))
            && workspace_permits(&self.permission, action.permission)
            && [attested, agent, workspace]
                .into_iter()
                .all(|caps| allows(caps, action.capability, worker))
            // The workspace and native binding determine the permitted role.
            && allows(machine, action.capability, true)
    }
}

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

pub fn read_action(method: &'static str) -> AgentAction {
    AgentAction {
        method,
        capability: method,
        role: "worker",
        permission: Permission::Read,
    }
}

pub async fn authorize_session_list(
    db: &mut PgConnection,
    subject: &CredentialIdentity,
    project: &str,
) -> Result<(), Error> {
    if subject.audience == Audience::Owner {
        grants(db, subject, Some(project), None).await?;
    } else {
        let live = live_agent_actions(db, &subject.id, Some(project)).await?;
        let permitted = live.is_some_and(|live| {
            ["worker", "reviewer", "orchestrator"]
                .into_iter()
                .any(|role| {
                    live.permits(AgentAction {
                        role,
                        ..read_action("session_list")
                    })
                })
        });
        if !permitted {
            return Err(Error::Unauthorized);
        }
    }
    Ok(())
}

pub async fn authorize_deliveries(
    db: &mut PgConnection,
    subject: &CredentialIdentity,
    project: &str,
) -> Result<(), Error> {
    if subject.audience == Audience::Owner {
        grants(db, subject, Some(project), None).await?;
    } else {
        let live = live_agent_actions(db, &subject.id, Some(project)).await?;
        if !live.is_some_and(|live| {
            ["worker", "reviewer"].into_iter().any(|role| {
                live.permits(AgentAction {
                    role,
                    ..read_action("message_delivery_list")
                })
            })
        }) {
            return Err(Error::Unauthorized);
        }
    }
    Ok(())
}

pub async fn owner_task_project(
    db: &mut PgConnection,
    subject: &CredentialIdentity,
    task: &str,
) -> Result<String, checklist_store_projects::ReadError> {
    if !checklist_domain::identity::identifier_valid(task) {
        return Err(checklist_store_projects::ReadError::Rule(
            "INVALID_INPUT",
            serde_json::json!({"field": "task_id"}),
        ));
    }
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT t.project_id::text, t.id::text FROM checklist.tickets t JOIN checklist.project_grants g
          ON g.project_id=t.project_id AND g.issuer_id=$1 AND g.revoked_at IS NULL
         WHERE (t.id=$2 OR t.key=$2) AND NOT t.purged
         ORDER BY (t.id=$2) DESC, t.project_id LIMIT 2",
    )
    .bind(&subject.id)
    .bind(task)
    .fetch_all(db)
    .await?;
    if rows.is_empty() {
        return Err(checklist_store_projects::ReadError::Rule(
            "NOT_FOUND",
            serde_json::json!({"field": "task_id"}),
        ));
    }
    if rows.len() > 1 && rows[0].1 != task {
        return Err(checklist_store_projects::ReadError::Rule(
            "CONFLICT",
            serde_json::json!({"field": "task_id"}),
        ));
    }
    Ok(rows[0].0.clone())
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

fn workflow_action(live: &LiveAgentActions, method: &'static str) -> Option<AgentAction> {
    workflow_actions(method)
        .into_iter()
        .find(|action| live.permits(*action))
}

fn workflow_actions(method: &'static str) -> Vec<AgentAction> {
    let roles: &[&str] = match method {
        "task_context"
        | "batch_get"
        | "batch_list"
        | "review_request_get"
        | "review_context"
        | "review_prepare"
        | "review_batch_inputs" => &["worker", "reviewer"],
        _ => &["worker"],
    };
    roles
        .iter()
        .map(|&role| AgentAction {
            role,
            ..read_action(method)
        })
        .collect()
}

#[cfg(test)]
#[path = "live_actions_tests.rs"]
mod tests;
