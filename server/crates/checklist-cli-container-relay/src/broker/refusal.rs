//! Stable MCP errors for the container broker. Each message names its code, says that the call was
//! not sent, and gives the next step (CL-820).

use crate::Refusal;
use checklist_client::commands::mcp::{PROOF_PENDING, tool_error, tool_error_details};
use serde_json::{Value, json};
use uuid::Uuid;

pub(super) fn deadline_expired(id: Value) -> Value {
    reject(
        id,
        "CHECKLIST_UNAVAILABLE",
        "Checklist did not send this call before its time ended. Send it again.",
    )
}

pub(super) fn enrollment_refusal(id: Value, reason: impl std::fmt::Display) -> Value {
    let diagnostic_id = Uuid::new_v4();
    eprintln!(
        "checklist-container-host: enrollment failed diagnostic_id={diagnostic_id} reason={reason}"
    );
    tool_error_details(
        id,
        "CHECKLIST_UNAVAILABLE",
        "CHECKLIST_UNAVAILABLE: Checklist did not send this call, because it could not enroll this conversation. Send it again.",
        json!({"diagnostic_id":diagnostic_id}),
        None,
    )
}

/// The refusal of a call without a proved conversation. A pending one carries the mark that lets
/// the shim ask again.
pub(super) fn unidentified(id: Value, refusal: Refusal) -> Value {
    let (reason, next_step) = match refusal {
        Refusal::CodexThreadRequired => (
            "a call on a shared Codex channel needs native threadId metadata",
            "Send it again from an active Codex thread.",
        ),
        Refusal::CodexRolloutMissing => (
            "Codex has no open rollout file for this thread yet",
            "Send it again after the first turn starts.",
        ),
        Refusal::CodexRolloutUnproven => (
            "it could not verify the held Codex rollout file (changed, unreadable, or outside bounds)",
            "Send it again once the rollout settles.",
        ),
        Refusal::CodexWorkspaceMismatch => (
            "the Codex rollout workspace no longer matches this channel's approved workspace",
            "Start a thread in the target workspace.",
        ),
        Refusal::AmbiguousSession => (
            "more than one live conversation matched it",
            "Start a fresh conversation and send it from there.",
        ),
        Refusal::TranscriptLimit => (
            "a Claude transcript folder of this project, or a subagent folder in it, has more entries than it may check",
            "Send it again after the operator raised the limit or archived old transcripts. A new conversation does not help.",
        ),
        Refusal::Unavailable => ("it could not read the call's proof", "Send it again."),
        _ => (
            "it is missing verified conversation proof (transcript, rollout, or Antigravity conversation database)",
            "Send the same call again from an active provider turn, as the last or only tool call of its message.",
        ),
    };
    let message = format!("Checklist did not send this call, because {reason}. {next_step}");
    let mut reply = reject(id, refusal.code(), &message);
    if refusal == Refusal::ProofPending {
        reply[PROOF_PENDING] = json!(true);
    }
    reply
}

pub(super) fn reject(id: Value, code: &str, message: &str) -> Value {
    tool_error(id, code, &format!("{code}: {message}"), None)
}
