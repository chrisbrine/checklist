//! Stable MCP errors for the container broker.

use crate::Refusal;
use checklist_client::commands::mcp::{tool_error, tool_error_details};
use serde_json::{Value, json};
use uuid::Uuid;

pub(super) fn deadline_expired(id: Value) -> Value {
    reject(id, "CHECKLIST_UNAVAILABLE", "Checklist request expired.")
}

pub(super) fn enrollment_refusal(id: Value, reason: impl std::fmt::Display) -> Value {
    let diagnostic_id = Uuid::new_v4();
    eprintln!(
        "checklist-container-host: enrollment failed diagnostic_id={diagnostic_id} reason={reason}"
    );
    tool_error_details(
        id,
        "CHECKLIST_UNAVAILABLE",
        "Checklist could not enroll this conversation.",
        json!({"diagnostic_id":diagnostic_id}),
        None,
    )
}

pub(super) fn unidentified(id: Value, refusal: Refusal) -> Value {
    let message = match refusal {
        Refusal::CodexThreadRequired => {
            "Missing native threadId metadata on a shared Codex channel. Retry from an active Codex thread."
        }
        Refusal::CodexRolloutMissing => {
            "Codex has no open rollout file for this thread yet. Retry after the first turn starts."
        }
        Refusal::CodexRolloutUnproven => {
            "Checklist could not verify the held Codex rollout file (changed, unreadable, or outside bounds). Retry the call once the rollout settles."
        }
        Refusal::CodexWorkspaceMismatch => {
            "The Codex rollout workspace no longer matches this channel's approved workspace. Start a thread in the target workspace."
        }
        Refusal::AmbiguousSession => {
            "More than one live conversation matched this call. Start a fresh conversation and retry."
        }
        _ => {
            "Missing verified conversation proof (transcript, rollout, or Antigravity conversation database). Retry from an active provider turn."
        }
    };
    reject(id, refusal.code(), message)
}

pub(super) fn reject(id: Value, code: &str, message: &str) -> Value {
    tool_error(id, code, message, None)
}
