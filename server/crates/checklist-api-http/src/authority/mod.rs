//! Owned registration fragment. Native closure and host proof are internal inputs.

use checklist_domain::identity::Permission;
use checklist_store_runtime::identity::AgentAction;

pub const COMMANDS: &[&str] = &[
    "work_claim",
    "work_checkpoint",
    "work_release",
    "work_recover",
    "work_scope_adjust",
    "work_takeover",
    "work_handoff_offer",
    "work_handoff_accept",
    "work_handoff",
    "work_delegate",
    "work_child_accept",
];

pub const OWNER_COMMANDS: &[&str] = &[
    "work_claim",
    "work_claim_recover",
    "work_checkpoint",
    "work_release",
    "work_recover",
];

/// The public input never sets the authority role or physical proof.
pub fn agent_action(method: &str, review: bool) -> Option<AgentAction> {
    let method = COMMANDS.iter().copied().find(|name| *name == method)?;
    Some(AgentAction {
        method,
        capability: method,
        role: if review { "reviewer" } else { "worker" },
        permission: Permission::Write,
    })
}

/// Persist the semantic reply and deliver the capability through the immediate
/// response only. Exact lost-reply recovery calls the store's rotation hook
/// after checking the original command digest and current actor.
#[cfg(feature = "difftest-fixture")]
pub fn take_claim_token(outcome: &mut serde_json::Value) -> Option<String> {
    outcome
        .as_object_mut()?
        .remove("claim_token")?
        .as_str()
        .map(str::to_owned)
}
