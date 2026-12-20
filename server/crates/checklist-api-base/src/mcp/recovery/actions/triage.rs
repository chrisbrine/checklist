//! Triage orchestration recovery next actions (CL-779).

use super::super::{CallHint, builders::action, targets::safe_id};
use serde_json::{Map, Value, json};

const RESUME_REASON: &str = "Resume the same verified native conversation";

/// Point the orchestrator's own re-enrolled session at resume, and a different session's
/// refused resume at reasoned takeover. Other refusals keep the generic read.
pub(super) fn next_action(hint: &CallHint<'_>, code: &str, details: &Value) -> Option<Value> {
    let project = safe_id(&hint.args["project_id"])?;
    let triage = safe_id(&details["triage_id"])?;
    let mut args = Map::new();
    args.insert("project_id".into(), json!(project));
    args.insert("triage_id".into(), json!(triage));
    match code {
        "TRIAGE_ORCHESTRATION_RECOVERY_REQUIRED" => {
            args.insert(
                "expected_revision".into(),
                json!(revision(&details["expected_revision"])?),
            );
            args.insert("action".into(), json!("resume"));
            args.insert("reason".into(), json!(RESUME_REASON));
            Some(action(
                "triage_orchestrate",
                "command",
                args,
                "Resume your own Triage orchestration with this command (omit command_id), then retry the refused change as a new intent with the Triage's new revision.",
            ))
        }
        "TRIAGE_ORCHESTRATED"
            if hint.tool == "triage_orchestrate" && details["takeover_command"].is_object() =>
        {
            if let Some(revision) = revision(&hint.args["expected_revision"]) {
                args.insert("expected_revision".into(), json!(revision));
            }
            args.insert("action".into(), json!("takeover"));
            Some(action(
                "triage_orchestrate",
                "command",
                args,
                "Take the Triage over with this command and your own non-empty reason as a new intent (omit command_id); takeover keeps every member and claim.",
            ))
        }
        _ => None,
    }
}

fn revision(value: &Value) -> Option<i64> {
    value.as_i64().filter(|revision| *revision >= 0)
}

#[cfg(test)]
mod tests {
    use super::super::next_action as dispatch;
    use super::*;

    fn hint<'a>(tool: &'a str, args: &'a Value) -> CallHint<'a> {
        CallHint {
            tool,
            read_only: false,
            args,
        }
    }

    #[test]
    fn recovery_refusal_points_at_a_ready_resume_command() {
        let args = json!({"project_id": "proj-1", "group_id": "TRI-T1", "action": "add"});
        let details = json!({"triage_id": "triage-1", "expected_revision": 7,
            "orchestrator_session_id": "session-1"});
        let code = "TRIAGE_ORCHESTRATION_RECOVERY_REQUIRED";
        for tool in ["group_membership", "task_create", "task_bulk_edit"] {
            let next = dispatch(&hint(tool, &args), code, &details, &Value::Null).unwrap();
            assert_eq!(next["tool"], "triage_orchestrate");
            assert_eq!(next["kind"], "command");
            assert_eq!(
                next["arguments"],
                json!({"project_id": "proj-1", "triage_id": "triage-1", "expected_revision": 7,
                    "action": "resume", "reason": RESUME_REASON})
            );
        }
        let unsafe_revision = json!({"triage_id": "triage-1", "expected_revision": -1});
        assert!(next_action(&hint("group_membership", &args), code, &unsafe_revision).is_none());
    }

    #[test]
    fn refused_resume_from_another_session_points_at_takeover_without_a_reason() {
        let args = json!({"project_id": "proj-1", "triage_id": "TRI-T1", "expected_revision": 4,
            "action": "resume", "reason": "mine"});
        let details = json!({"triage_id": "triage-1", "orchestrator_session_id": "session-1",
            "takeover_command": {"method": "triage_orchestrate"}});
        let next = dispatch(
            &hint("triage_orchestrate", &args),
            "TRIAGE_ORCHESTRATED",
            &details,
            &Value::Null,
        )
        .unwrap();
        assert_eq!(
            next["arguments"],
            json!({"project_id": "proj-1", "triage_id": "triage-1", "expected_revision": 4,
                "action": "takeover"})
        );
        assert!(next["description"].as_str().unwrap().contains("reason"));
    }

    #[test]
    fn a_stranger_membership_refusal_keeps_the_generic_read() {
        let args = json!({"project_id": "proj-1", "group_id": "TRI-T1"});
        let details = json!({"triage_id": "triage-1", "orchestrator_session_id": "session-1"});
        assert!(
            next_action(
                &hint("group_membership", &args),
                "TRIAGE_ORCHESTRATED",
                &details
            )
            .is_none()
        );
        let generic = dispatch(
            &hint("group_membership", &args),
            "TRIAGE_ORCHESTRATED",
            &details,
            &Value::Null,
        )
        .unwrap();
        assert_ne!(generic["tool"], "triage_orchestrate");
    }
}
