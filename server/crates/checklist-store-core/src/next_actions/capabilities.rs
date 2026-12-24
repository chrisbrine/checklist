//! Live per-project tool permission snapshots for authorized `next_read` and
//! `action_template` selection (CL-722).

use crate::agent_actions::{AgentAction, LiveAgentActions};
use checklist_domain::identity::Permission;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

const PICKUP: &[&str] = &["worker", "reviewer", "orchestrator"];
const WORK_REV: &[&str] = &["worker", "reviewer"];

const TOOL_SPECS: &[(&str, Permission, &[&str])] = &[
    ("session_inbox", Permission::Read, PICKUP),
    ("task_context", Permission::Read, WORK_REV),
    ("review_context", Permission::Read, WORK_REV),
    ("work_resume", Permission::Read, PICKUP),
    ("policy_get", Permission::Read, WORK_REV),
    ("triage_overview", Permission::Read, PICKUP),
    ("triage_list", Permission::Read, WORK_REV),
    ("message_delivery_list", Permission::Read, WORK_REV),
    ("work_wait_list", Permission::Read, PICKUP),
    ("human_request_get", Permission::Read, PICKUP),
    ("cleanup_job_get", Permission::Read, &["worker"]),
    ("my_work", Permission::Read, PICKUP),
    ("message_send", Permission::Write, WORK_REV),
    ("message_ack", Permission::Write, PICKUP),
    ("policy_acknowledge", Permission::Write, WORK_REV),
    ("cleanup_job_retry", Permission::Write, &["worker"]),
    ("review_record", Permission::Write, &["reviewer"]),
    ("triage_orchestrate", Permission::Write, &["orchestrator"]),
];

const PHASE_TOOLS: &[(&str, Permission)] = &[
    ("work_claim", Permission::Write),
    ("work_checkpoint", Permission::Write),
    ("work_takeover", Permission::Write),
];
const PHASE_ROLES: &[&str] = &["worker", "reviewer"];

/// Authorized tool names for one project under the caller's live grant intersection.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct ProjectTools {
    allowed: BTreeSet<String>,
    role_allowed: BTreeSet<String>,
}

fn spec_permitted(
    live: &LiveAgentActions,
    method: &'static str,
    permission: Permission,
    roles: &[&'static str],
) -> bool {
    roles.iter().any(|&role| {
        live.permits(AgentAction {
            method,
            capability: method,
            role,
            permission,
        })
    })
}

fn role_permitted(
    live: &LiveAgentActions,
    method: &'static str,
    permission: Permission,
    role: &'static str,
) -> Option<String> {
    let act = AgentAction {
        method,
        capability: method,
        role,
        permission,
    };
    live.permits(act).then(|| format!("{method}:{role}"))
}

fn collect_role_tools(live: &LiveAgentActions) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for &(method, permission) in PHASE_TOOLS {
        out.extend(
            PHASE_ROLES
                .iter()
                .filter_map(|&role| role_permitted(live, method, permission, role)),
        );
    }
    out
}

fn decode_string_set(val: &Value) -> BTreeSet<String> {
    val.as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

fn encode_project_tools(live: &LiveAgentActions) -> Value {
    let pt = ProjectTools::from_live(live);
    let tools: Vec<String> = pt.allowed.into_iter().collect();
    let role_tools: Vec<String> = pt.role_allowed.into_iter().collect();
    json!({"project_id": live.project, "tools": tools, "role_tools": role_tools})
}

fn decode_project_tools(row: &Value) -> Option<(String, ProjectTools)> {
    let project_id = row["project_id"].as_str()?;
    let allowed = decode_string_set(&row["tools"]);
    let role_allowed = decode_string_set(&row["role_tools"]);
    Some((
        project_id.to_owned(),
        ProjectTools {
            allowed,
            role_allowed,
        },
    ))
}

impl ProjectTools {
    fn from_live(live: &LiveAgentActions) -> Self {
        let allowed = TOOL_SPECS
            .iter()
            .filter(|&&(method, permission, roles)| spec_permitted(live, method, permission, roles))
            .map(|&(method, _, _)| method.to_owned())
            .collect();
        let role_allowed = collect_role_tools(live);
        Self {
            allowed,
            role_allowed,
        }
    }

    fn permits(&self, tool: &str) -> bool {
        tool == "service_info" || self.allowed.contains(tool)
    }

    fn permits_role(&self, tool: &str, role: &str) -> bool {
        self.role_allowed.contains(&format!("{tool}:{role}"))
    }
}

/// Per-project live tool permissions for the calling `my_work` session.
#[derive(Clone, Debug)]
pub struct CallerCapabilities(CapabilitiesInner);

#[derive(Clone, Debug)]
enum CapabilitiesInner {
    /// Owner or unrestricted synthetic unit-test context without broker grant rows.
    Unrestricted,
    /// Verified agent session bounded by its live per-project grant intersection.
    Scoped(BTreeMap<String, ProjectTools>),
}

impl Default for CallerCapabilities {
    fn default() -> Self {
        Self(CapabilitiesInner::Unrestricted)
    }
}

impl CallerCapabilities {
    /// Encode live broker project grants into compact JSON rows for internal transport.
    pub fn encode_live(actions: &[LiveAgentActions]) -> Vec<Value> {
        actions.iter().map(encode_project_tools).collect()
    }

    /// Decode compact JSON rows produced by [`Self::encode_live`].
    /// Empty rows represent an owner or synthetic context with unrestricted reads.
    pub fn decode_rows(rows: &[Value]) -> Self {
        if rows.is_empty() {
            return Self(CapabilitiesInner::Unrestricted);
        }
        let map = rows.iter().filter_map(decode_project_tools).collect();
        Self(CapabilitiesInner::Scoped(map))
    }

    pub(super) fn permits(&self, project_id: Option<&str>, tool: &str) -> bool {
        if tool == "service_info" {
            return true;
        }
        match &self.0 {
            CapabilitiesInner::Unrestricted => true,
            CapabilitiesInner::Scoped(map) => project_id
                .and_then(|pid| map.get(pid))
                .is_some_and(|tools| tools.permits(tool)),
        }
    }

    pub(super) fn permits_for_phase(
        &self,
        project_id: Option<&str>,
        tool: &str,
        is_review: bool,
    ) -> bool {
        let role = if is_review { "reviewer" } else { "worker" };
        match &self.0 {
            CapabilitiesInner::Unrestricted => true,
            CapabilitiesInner::Scoped(map) => project_id
                .and_then(|pid| map.get(pid))
                .is_some_and(|tools| tools.permits_role(tool, role)),
        }
    }
}
