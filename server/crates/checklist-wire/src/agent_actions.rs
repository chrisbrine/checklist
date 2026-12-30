//! Pure agent action descriptors and live broker capability intersection.

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const FULL_AGENT_CAPABILITY: &str = "full";
pub const CODEX_HANDOFF_REPORT_CAPABILITY: &str = "codex_handoff_report";

#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Permission {
    Read,
    Write,
}

impl Permission {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
        }
    }
}

/// A route-declared operation. The HTTP/MCP method registry supplies these
/// values. Clients never nominate another capability or role for a route.
#[derive(Clone, Copy)]
pub struct AgentAction {
    pub method: &'static str,
    pub capability: &'static str,
    pub role: &'static str,
    pub permission: Permission,
}

#[derive(Clone, Eq, PartialEq)]
pub struct LiveAgentActions {
    pub project: String,
    pub generation: i64,
    permission: String,
    roles: Value,
    capabilities: [Value; 4],
    owner_capabilities: Option<Value>,
}

pub fn workspace_permits(permission: &str, required: Permission) -> bool {
    permission == "write" || (permission == "read" && required == Permission::Read)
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
    pub fn from_row(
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

pub fn read_action(method: &'static str) -> AgentAction {
    AgentAction {
        method,
        capability: method,
        role: "worker",
        permission: Permission::Read,
    }
}

pub fn workflow_action(live: &LiveAgentActions, method: &'static str) -> Option<AgentAction> {
    workflow_actions(method)
        .into_iter()
        .find(|action| live.permits(*action))
}

pub fn workflow_actions(method: &'static str) -> Vec<AgentAction> {
    let roles: &[&str] = match method {
        "work_resume"
        | "task_find_related"
        | "work_impact_preview"
        | "work_wait_list"
        | "triage_overview"
        | "triage_parallel_suggest"
        | "triage_outcome"
        | "work_reservations_preview"
        | "work_handoff_prepare" => &["worker", "reviewer", "orchestrator"],
        "task_context"
        | "batch_get"
        | "batch_list"
        | "review_request_get"
        | "review_context"
        | "review_prepare"
        | "review_prepare_assessment"
        | "review_batch_inputs"
        | "work_validate" => &["worker", "reviewer"],
        // work_submit_prepare and other worker-only reads:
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

pub fn catalog_permissions_from(
    live: Option<&LiveAgentActions>,
    tools: &[Vec<AgentAction>],
) -> (Option<String>, Vec<bool>) {
    let permitted = tools
        .iter()
        .map(|actions| live.is_some_and(|l| actions.iter().any(|a| l.permits(*a))))
        .collect();
    (live.map(|a| a.project.clone()), permitted)
}

#[cfg(test)]
#[path = "agent_actions_tests.rs"]
mod tests;
