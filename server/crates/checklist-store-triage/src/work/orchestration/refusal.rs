//! Refusals that name the supported route back to Triage authority (CL-779).
use super::{Actor, Current, Fault};
use serde_json::{Value, json};

const RECOVERY_REASON: &str = "This session orchestrates the Triage, but its authorization generation changed \
    (a re-enrollment or a new process of the same conversation). Resume the orchestration, then retry this change.";
const ORCHESTRATED_STEP: &str = "Send a note to the Triage orchestrator (message_send with triage_id), or ask the owner. \
    If this conversation orchestrated the Triage under an earlier Checklist session ID, take it over with \
    triage_orchestrate action=takeover and a reason.";
const RESUME_ELSEWHERE_REASON: &str = "Resume only reattaches the orchestrator's own Checklist session. This call \
    comes from a different session ID (for example a new provider process of the same conversation), so take the \
    Triage over with triage_orchestrate action=takeover and a reason.";

impl Current {
    /// Refuse a member change by a non-owner caller that does not hold the current binding.
    /// The orchestrator's own session after a verified re-enrollment is told to resume.
    pub(in crate::work) fn membership_refusal(
        &self,
        actor: &Actor,
        expected_revision: i64,
    ) -> Fault {
        if self.verified_rebind(actor) {
            return Fault::Rule(
                "TRIAGE_ORCHESTRATION_RECOVERY_REQUIRED",
                json!({
                    "triage_id": self.triage, "orchestrator_session_id": self.session,
                    "expected_revision": expected_revision, "reason": RECOVERY_REASON,
                    "resume_command": self.command("resume", Some(expected_revision)),
                }),
            );
        }
        Fault::Rule(
            "TRIAGE_ORCHESTRATED",
            json!({
                "triage_id": self.triage, "orchestrator_session_id": self.session,
                "recovery_step": ORCHESTRATED_STEP,
            }),
        )
    }

    /// Refuse an unverified resume. Another session's orchestration names reasoned takeover;
    /// the same session keeps the plain authority refusal.
    pub(super) fn resume_refusal(previous: Option<&Self>, actor: &Actor) -> Fault {
        let Some(previous) = previous.filter(|row| row.session != actor.issuer) else {
            return Fault::code("FORBIDDEN");
        };
        Fault::Rule(
            "TRIAGE_ORCHESTRATED",
            json!({
                "triage_id": previous.triage, "orchestrator_session_id": previous.session,
                "reason": RESUME_ELSEWHERE_REASON,
                "takeover_command": previous.command("takeover", None),
            }),
        )
    }

    fn command(&self, action: &str, expected_revision: Option<i64>) -> Value {
        let mut arguments =
            json!({"project_id": self.project, "triage_id": self.triage, "action": action});
        if let Some(revision) = expected_revision {
            arguments["expected_revision"] = json!(revision);
            arguments["reason"] = json!("Resume the same verified native conversation");
        }
        json!({"method": "triage_orchestrate", "arguments": arguments})
    }
}
