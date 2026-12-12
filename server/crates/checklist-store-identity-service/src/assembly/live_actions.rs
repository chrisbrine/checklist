//! Role and capability selection for authenticated read snapshots.
use super::authorization::MAX_PROJECTS;
use super::{
    AgentAction, Audience, CredentialIdentity, Error, Permission, PgConnection, Value, grants,
};
use checklist_domain::identity::{CODEX_HANDOFF_REPORT_CAPABILITY, FULL_AGENT_CAPABILITY};
use checklist_store_identity::broker::workspace_permits;

#[derive(Eq, PartialEq)]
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

async fn fetch_actions(
    db: &mut PgConnection,
    issuer: &str,
    project: Option<&str>,
) -> Result<Option<LiveAgentActions>, Error> {
    let statement = format!("{LIVE_ACTIONS_SELECT} WHERE project_id=COALESCE($2,primary_project)");
    let row: Option<Grants> = sqlx::query_as(sqlx::AssertSqlSafe(statement))
        .bind(issuer)
        .bind(project)
        .fetch_optional(db)
        .await?;
    Ok(row.map(Into::into))
}

const LIVE_ACTIONS_SELECT: &str =
    "SELECT project_id::text AS project,generation::bigint,permission,roles,
            attested,owner_capabilities,agent,workspace,machine
     FROM checklist.broker_project_access($1,NULL)";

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

impl From<Grants> for LiveAgentActions {
    fn from(row: Grants) -> Self {
        Self {
            project: row.project,
            generation: row.generation,
            permission: row.permission,
            roles: row.roles,
            capabilities: [row.attested, row.agent, row.workspace, row.machine],
            owner_capabilities: row.owner_capabilities,
        }
    }
}

/// Read the live broker capability intersection for every accessible project.
pub async fn live_agent_actions_all(
    db: &mut PgConnection,
    issuer: &str,
) -> Result<Vec<LiveAgentActions>, Error> {
    let statement = format!("{LIVE_ACTIONS_SELECT} ORDER BY project_id LIMIT $2");
    let rows: Vec<Grants> = sqlx::query_as(sqlx::AssertSqlSafe(statement))
        .bind(issuer)
        .bind(MAX_PROJECTS + 1)
        .fetch_all(db)
        .await?;
    if rows.len() > MAX_PROJECTS as usize {
        return Err(Error::Conflict);
    }
    Ok(rows.into_iter().map(Into::into).collect())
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
    let action = if subject.audience == Audience::Owner {
        None
    } else {
        let live = live_agent_actions(db, &subject.id, Some(project))
            .await?
            .ok_or(Error::Unauthorized)?;
        Some(workflow_action(&live, method).ok_or(Error::Unauthorized)?)
    };
    grants(db, subject, Some(project), action).await?;
    Ok(action)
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
mod tests {
    use super::*;
    use serde_json::json;

    const METHODS: [&str; 7] = [
        "task_context",
        "batch_get",
        "batch_list",
        "review_request_get",
        "review_context",
        "review_prepare",
        "review_batch_inputs",
    ];

    #[test]
    fn each_workflow_read_keeps_its_exact_capability_and_explicit_roles() {
        for method in METHODS {
            let actions = workflow_actions(method);
            assert_eq!(actions.len(), 2, "{method}");
            for (action, role) in actions.iter().zip(["worker", "reviewer"]) {
                assert_eq!(action.method, method);
                assert_eq!(action.capability, method);
                assert_eq!(action.role, role);
                assert!(matches!(action.permission, Permission::Read));
            }
        }
        assert_eq!(workflow_actions("unregistered")[0].role, "worker");
    }

    fn live(role: &str, method: &str) -> LiveAgentActions {
        LiveAgentActions {
            project: "synthetic-project".into(),
            generation: 1,
            permission: "read".into(),
            roles: json!([role]),
            capabilities: std::array::from_fn(|_| json!([method])),
            owner_capabilities: None,
        }
    }

    fn assert_grant_layers(role: &str, method: &'static str) {
        assert!(
            workflow_action(&live(role, method), method).is_some(),
            "{role}/{method}"
        );
        for denied in 0..4 {
            let mut fixture = live(role, method);
            fixture.capabilities[denied] = json!([]);
            assert!(
                workflow_action(&fixture, method).is_none(),
                "{role}/{method}/{denied}"
            );
        }
    }

    #[test]
    fn every_workflow_read_requires_each_capability_intersection_and_explicit_role() {
        for method in METHODS {
            for role in ["worker", "reviewer"] {
                assert_grant_layers(role, method);
            }
            for role in ["assistant", "orchestrator"] {
                assert!(
                    workflow_action(&live(role, method), method).is_none(),
                    "{role}/{method}"
                );
            }
        }
    }

    #[test]
    fn owner_override_extends_worker_calls_without_adding_roles_or_native_report_authority() {
        let action = read_action("project_list");
        let mut grants = live("worker", "project_list");
        grants.capabilities[0] = json!([]);
        grants.owner_capabilities = Some(json!(["full"]));
        assert!(grants.permits(action));

        let report = CODEX_HANDOFF_REPORT_CAPABILITY;
        grants.capabilities[1..].fill(json!([report]));
        assert!(!grants.permits(read_action(report)));

        grants.roles = json!(["reviewer"]);
        grants.capabilities[1..].fill(json!(["project_list"]));
        assert!(!grants.permits(action));
        assert!(!grants.permits(AgentAction {
            role: "reviewer",
            ..action
        }));
    }

    fn write_action(method: &'static str, role: &'static str) -> AgentAction {
        AgentAction {
            role,
            permission: Permission::Write,
            ..read_action(method)
        }
    }

    fn full_worker(permission: &str) -> LiveAgentActions {
        LiveAgentActions {
            permission: permission.into(),
            capabilities: std::array::from_fn(|_| json!([FULL_AGENT_CAPABILITY])),
            ..live("worker", "unused")
        }
    }

    const FULL_ROLE_ACTIONS: [(&str, &str); 5] = [
        ("review_record", "reviewer"),
        ("batch_review_record", "reviewer"),
        ("review_draft_save", "reviewer"),
        ("review_evidence_add", "reviewer"),
        ("triage_orchestrate", "orchestrator"),
    ];

    #[test]
    fn full_worker_session_holds_reviewer_and_orchestrator_actions() {
        let grants = full_worker("write");
        for (method, role) in FULL_ROLE_ACTIONS {
            assert!(grants.permits(write_action(method, role)), "{method}");
        }
        assert!(grants.permits(write_action("work_claim", "worker")));
        assert!(!grants.permits(write_action(FULL_AGENT_CAPABILITY, "reviewer")));
        assert!(!grants.permits(write_action("review_record", "assistant")));
    }

    #[test]
    fn full_roles_keep_workspace_permission_and_machine_ceiling() {
        let read_only = full_worker("read");
        for (method, role) in FULL_ROLE_ACTIONS {
            assert!(!read_only.permits(write_action(method, role)), "{method}");
        }
        assert!(read_only.permits(AgentAction {
            role: "reviewer",
            ..read_action("review_context")
        }));
        let mut ceiling = full_worker("write");
        ceiling.capabilities[3] = json!(["work_claim"]);
        assert!(!ceiling.permits(write_action("review_record", "reviewer")));
        ceiling.capabilities[3] = json!(["review_record"]);
        assert!(ceiling.permits(write_action("review_record", "reviewer")));
    }

    #[test]
    fn explicit_grants_keep_their_exact_roles() {
        let action = write_action("review_record", "reviewer");
        let mut worker = live("worker", "review_record");
        worker.permission = "write".into();
        assert!(!worker.permits(action));
        for layer in 0..3 {
            let mut partial = full_worker("write");
            partial.capabilities[layer] = json!(["review_record"]);
            assert!(!partial.permits(action), "{layer}");
        }
        let mut reviewer = live("reviewer", "review_record");
        reviewer.permission = "write".into();
        assert!(reviewer.permits(action));
        assert!(!reviewer.permits(write_action("review_record", "orchestrator")));
        let mut no_worker = full_worker("write");
        no_worker.roles = json!(["reviewer"]);
        assert!(!no_worker.permits(write_action("triage_orchestrate", "orchestrator")));
    }

    #[test]
    fn full_session_with_an_attested_reviewer_role_records_reviews() {
        let mut grants = full_worker("write");
        grants.roles = json!(["reviewer", "worker"]);
        assert!(grants.permits(write_action("review_record", "reviewer")));
        assert!(grants.permits(write_action("triage_orchestrate", "orchestrator")));
    }

    #[test]
    fn owner_full_replacement_supplies_the_full_roles() {
        let mut grants = full_worker("write");
        grants.capabilities[0] = json!(["work_claim"]);
        let action = write_action("review_record", "reviewer");
        assert!(!grants.permits(action));
        grants.owner_capabilities = Some(json!([FULL_AGENT_CAPABILITY]));
        assert!(grants.permits(action));
    }
}
