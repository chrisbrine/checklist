//! Pure workflow eligibility evaluation for worker `task_context` projections.

#[path = "actions.rs"]
mod actions;
#[path = "decision.rs"]
mod decision;
#[path = "review_actions.rs"]
mod review_actions;
#[cfg(test)]
#[path = "rules_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "rules_tests_guards.rs"]
mod tests_guards;
#[path = "unclaimed_actions.rs"]
mod unclaimed_actions;

use checklist_domain::identity::{CODEX_HANDOFF_REPORT_CAPABILITY, Digest, FULL_AGENT_CAPABILITY};
use checklist_domain::tickets::closing;
use serde::Serialize;
use serde_json::{Map, Value, json};

const ROLE_NONE: &str = "none";
const ROLE_OWNER: &str = "owner";
const ROLE_HOLDER: &str = "holder";
const ROLE_IMPLEMENTER: &str = "implementer";
const ROLE_REVIEWER: &str = "reviewer";
const ROLE_COORDINATOR: &str = "coordinator";

#[derive(Clone, Debug)]
pub(super) struct CallerGrants {
    pub(super) has_write_binding: bool,
    pub(super) permission: String,
    pub(super) roles: Value,
    pub(super) attested: Value,
    pub(super) owner_capabilities: Option<Value>,
    pub(super) agent: Value,
    pub(super) workspace: Value,
    pub(super) machine: Value,
    pub(super) provider: String,
}

impl CallerGrants {
    fn permits(&self, role: &str, write: bool, capability: &str) -> bool {
        if !self.permission_allows(write) {
            return false;
        }
        let attested = self
            .owner_capabilities
            .as_ref()
            .filter(|_| capability != CODEX_HANDOFF_REPORT_CAPABILITY)
            .unwrap_or(&self.attested);
        let full =
            matches!(role, "reviewer" | "orchestrator") && self.full_worker_grants_with(attested);
        let worker_layer = role == "worker" || full;
        let effective = if worker_layer {
            attested
        } else {
            &self.attested
        };
        (full || has_value(&self.roles, role))
            && [effective, &self.agent, &self.workspace]
                .into_iter()
                .all(|layer| layer_allows(layer, capability, worker_layer))
            && layer_allows(&self.machine, capability, true)
    }

    fn policy_allows(&self, effective_policy: &Value, review: bool) -> bool {
        let attested = self.owner_capabilities.as_ref().unwrap_or(&self.attested);
        let has_role = has_value(&self.roles, if review { "reviewer" } else { "worker" })
            || (review && self.full_worker_grants_with(attested));
        has_role && provider_allowed_for_role(effective_policy, &self.provider, review)
    }

    fn permission_allows(&self, write: bool) -> bool {
        self.permission == "write" || (!write && self.permission == "read")
    }

    fn full_worker_grants_with(&self, attested: &Value) -> bool {
        has_value(&self.roles, "worker")
            && [attested, &self.agent, &self.workspace]
                .into_iter()
                .all(is_full_singleton)
    }
}

pub(super) fn provider_allowed_for_role(
    effective_policy: &Value,
    provider: &str,
    review: bool,
) -> bool {
    let policy_role = if review { "reviewer" } else { "implementer" };
    has_value(&effective_policy["allowed_providers"], provider)
        && has_value(
            &effective_policy["roles"][policy_role]["providers"],
            provider,
        )
}

#[derive(Clone, Debug)]
pub(super) struct ActiveAttemptFacts {
    pub(super) id: String,
    pub(super) revision: i64,
    pub(super) phase: String,
    pub(super) owner_held: bool,
    pub(super) holder_is_caller: bool,
    pub(super) bound_to_caller: bool,
    pub(super) same_store: bool,
    pub(super) returned_from_review: bool,
    pub(super) policy_authority_revoked: bool,
    pub(super) pending_policy_revision: bool,
    pub(super) has_writable_children: bool,
    pub(super) has_active_source_execution: bool,
    pub(super) has_active_file_scopes: bool,
    pub(super) workspace_matches_caller: bool,
    pub(super) review_request_id: Option<String>,
    pub(super) manifest_id: Option<String>,
    pub(super) gate: Option<String>,
    pub(super) active_review_target_valid: bool,
    pub(super) caller_is_review_contributor: bool,
    pub(super) draft_ready_for_orchestrator: bool,
    pub(super) draft_submittable_by_caller: bool,
}

#[derive(Clone, Debug)]
pub(super) struct ReviewRequestFacts {
    pub(super) id: String,
    pub(super) manifest_id: String,
    pub(super) gate: String,
    pub(super) state: String,
    pub(super) revision: i64,
    pub(super) current_manifest_match: bool,
    pub(super) gate_in_manifest: bool,
    pub(super) caller_is_contributor: bool,
}

#[derive(Clone, Debug)]
pub(super) struct ReleaseSetFacts {
    pub(super) name: String,
    pub(super) all_members_ready: bool,
    pub(super) expected_task_revisions: Map<String, Value>,
    pub(super) single_member: bool,
}

#[derive(Clone, Debug)]
pub(super) struct CompletionFacts {
    pub(super) manifest_matches_current: bool,
    pub(super) manifest_evidence_valid: bool,
    pub(super) required_gates: Vec<String>,
    pub(super) accepted_verdict_ids: Vec<String>,
    pub(super) missing_request_gates: Vec<String>,
    pub(super) has_ticket_source_execution: bool,
    pub(super) done_status_exists: bool,
    pub(super) release_set: Option<ReleaseSetFacts>,
}

#[derive(Clone, Debug)]
pub(super) struct TicketEligibilityInput {
    pub(super) project_id: String,
    pub(super) task_id: String,
    pub(super) project_archived: bool,
    pub(super) agent_rule_changes_allowed: bool,
    pub(super) policy_revision: i64,
    pub(super) effective_policy: Value,
    pub(super) task_revision: i64,
    pub(super) acceptance_revision: i64,
    pub(super) direction_cursor: Option<String>,
    pub(super) direction_cursor_required: bool,
    pub(super) status_category: String,
    pub(super) readiness: String,
    pub(super) brief_non_empty: bool,
    pub(super) has_epic: bool,
    pub(super) archived: bool,
    pub(super) trashed: bool,
    pub(super) purged: bool,
    pub(super) superseded: bool,
    pub(super) assigned_to_human: bool,
    pub(super) prerequisites_satisfied: bool,
    pub(super) active_verification: bool,
    pub(super) current_manifest_id: Option<String>,
    pub(super) queued_status_exists: bool,
    pub(super) active_status_exists: bool,
    pub(super) review_status_exists: bool,
    pub(super) retirement_safe: bool,
    pub(super) unresolved_directions: Vec<(String, i64)>,
    pub(super) unresolved_direction_count: i64,
    pub(super) blocking_request_count: i64,
    pub(super) blocking_findings: Vec<(String, i64)>,
    pub(super) blocking_finding_count: i64,
    pub(super) active_attempt: Option<ActiveAttemptFacts>,
    pub(super) open_review_requests: Vec<ReviewRequestFacts>,
    pub(super) completion: CompletionFacts,
    pub(super) caller: CallerGrants,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(in super::super) struct AllowedAction {
    pub(in super::super) action: &'static str,
    pub(in super::super) method: &'static str,
    pub(in super::super) role: &'static str,
    pub(in super::super) arguments: Value,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(in super::super) struct ContextEligibility {
    pub(in super::super) next_action: &'static str,
    pub(in super::super) next_responsible_role: &'static str,
    pub(in super::super) allowed_actions: Vec<AllowedAction>,
}

pub(super) fn evaluate(input: &TicketEligibilityInput) -> ContextEligibility {
    if is_terminal(input) {
        return ContextEligibility {
            next_action: "none",
            next_responsible_role: ROLE_NONE,
            allowed_actions: Vec::new(),
        };
    }
    let allowed_actions = actions::collect(input);
    let (next_responsible_role, next_action) = decision::decide(input, &allowed_actions);
    ContextEligibility {
        next_action,
        next_responsible_role,
        allowed_actions,
    }
}

pub(super) fn manifest_evidence_valid(digest: &[u8], evidence: &Value) -> bool {
    let Ok(calculated) = Digest::canonical(evidence) else {
        return false;
    };
    if digest != calculated.as_bytes() {
        return false;
    }
    let Some(artifacts) = evidence["artifact_refs"].as_array() else {
        return false;
    };
    if artifacts.len() > 1_000 {
        return false;
    }
    match evidence["kind"].as_str() {
        Some("decision") => artifacts.is_empty() && decision_evidence_valid(evidence),
        Some("source") => true,
        Some("artifact") => !artifacts.is_empty(),
        _ => false,
    }
}

fn decision_evidence_valid(evidence: &Value) -> bool {
    let Some(text) = evidence["decision"]["text"].as_str() else {
        return false;
    };
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.len() > 64_000 {
        return false;
    }
    evidence["decision"]["sha256"] == json!(Digest::hash(trimmed.as_bytes()))
}

fn is_terminal(input: &TicketEligibilityInput) -> bool {
    input.project_archived
        || input.purged
        || input.trashed
        || input.archived
        || input.superseded
        || closing(&input.status_category)
}

fn has_value(values: &Value, expected: &str) -> bool {
    values.get(expected).is_some()
        || values
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item == expected))
}

fn is_full_singleton(values: &Value) -> bool {
    values
        .as_array()
        .is_some_and(|items| items.len() == 1 && items[0] == FULL_AGENT_CAPABILITY)
}

fn layer_allows(values: &Value, capability: &str, full_permitted: bool) -> bool {
    let Some(items) = values.as_array() else {
        return false;
    };
    if capability == FULL_AGENT_CAPABILITY {
        return false;
    }
    if items.iter().any(|item| item == FULL_AGENT_CAPABILITY) {
        return full_permitted && items.len() == 1;
    }
    items.iter().any(|item| item == capability)
}

fn preferred_reviewer_provider(effective_policy: &Value) -> Option<String> {
    let allowed = effective_policy["allowed_providers"].as_array()?;
    let role_providers = effective_policy["roles"]["reviewer"]["providers"].as_array()?;
    if let Some(preferred) = effective_policy["roles"]["reviewer"]["preferred_provider"].as_str()
        && allowed.iter().any(|v| v == preferred)
        && role_providers.iter().any(|v| v == preferred)
    {
        return Some(preferred.to_owned());
    }
    role_providers
        .iter()
        .filter_map(Value::as_str)
        .find(|provider| allowed.iter().any(|v| v == *provider))
        .map(str::to_owned)
}
