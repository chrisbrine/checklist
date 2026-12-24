//! Triage orchestration recovery next actions (CL-779).

use super::super::{CallHint, builders::action, targets::safe_id};
use super::templates::{
    InputSpec, agent_judgment, attach_template_metadata, command_tpl, set_revision_or_missing,
};
use serde_json::{Map, Value, json};

const RESUME_REASON: &str = "Resume the same verified native conversation";
const RECOVERY_CODE: &str = "TRIAGE_ORCHESTRATION_RECOVERY_REQUIRED";

fn triage_overview_read(project: &str, triage: &str) -> Value {
    let mut args = Map::new();
    args.insert("project_id".into(), json!(project));
    args.insert("triage_id".into(), json!(triage));
    action(
        "triage_overview",
        "read",
        args,
        "Read current Triage state, orchestrator, and revision before mutating.",
    )
}

/// Point the orchestrator's own re-enrolled session at resume, and a different session's
/// refused resume at reasoned takeover. A `task_bulk_edit` `BULK_CONFLICT` carries the
/// recovery on its refused rows. Other refusals keep the generic read.
pub(super) fn next_action(hint: &CallHint<'_>, code: &str, details: &Value) -> Option<Value> {
    if code == "BULK_CONFLICT" {
        return next_action(hint, RECOVERY_CODE, bulk_recovery_row(details)?);
    }
    let project = safe_id(&hint.args["project_id"])?;
    let triage = safe_id(&details["triage_id"])?;
    let mut args = Map::new();
    args.insert("project_id".into(), json!(project));
    args.insert("triage_id".into(), json!(triage));
    match code {
        "TRIAGE_ORCHESTRATION_RECOVERY_REQUIRED" => {
            let rev = revision(&details["expected_revision"])?;
            Some(resume_action(project, triage, args, rev))
        }
        "TRIAGE_ORCHESTRATED"
            if hint.tool == "triage_orchestrate" && details["takeover_command"].is_object() =>
        {
            let rev = revision(&hint.args["expected_revision"]);
            Some(takeover_action(project, triage, args, rev))
        }
        _ => None,
    }
}

fn resume_action(project: &str, triage: &str, mut args: Map<String, Value>, rev: i64) -> Value {
    args.insert("expected_revision".into(), json!(rev));
    args.insert("action".into(), json!("resume"));
    args.insert("reason".into(), json!(RESUME_REASON));
    let mut out = action(
        "triage_orchestrate",
        "command",
        args,
        "Resume your own Triage orchestration with this command (omit command_id), then retry the refused change as a new intent with the Triage's new revision.",
    );
    let tpl = json!({
        "tool": "triage_orchestrate",
        "kind": "command",
        "callable": true,
        "needs_agent_input": false,
        "requires_prior_read": false,
        "arguments": out["arguments"],
        "description": out["description"],
    });
    attach_template_metadata(
        &mut out,
        triage_overview_read(project, triage),
        Some(tpl),
        Vec::new(),
        agent_judgment(
            "Confirm this is the same verified conversation before resuming your Triage orchestration.",
        ),
        true,
    );
    out
}

fn takeover_action(
    project: &str,
    triage: &str,
    mut args: Map<String, Value>,
    rev: Option<i64>,
) -> Value {
    let mut miss = vec![
        InputSpec {
            field: "reason",
            supplied_by: "agent",
            source: "agent_authored_takeover_reason",
            description: "Supply your own non-empty reason for taking over the Triage.",
        }
        .into_json(),
    ];
    set_revision_or_missing(
        &mut args,
        &mut miss,
        rev,
        "triage_overview.triage.revision",
        "Read the current Triage revision from triage_overview or triage_list.",
    );
    args.insert("action".into(), json!("takeover"));
    let mut out = action(
        "triage_orchestrate",
        "command",
        args,
        "Take the Triage over with this command and your own non-empty reason as a new intent (omit command_id); takeover keeps every member and claim.",
    );
    let tpl = command_tpl(&out, true);
    attach_template_metadata(
        &mut out,
        triage_overview_read(project, triage),
        Some(tpl),
        miss,
        agent_judgment(
            "Inspect the current Triage orchestrator via triage_overview and decide whether to take over with a reason.",
        ),
        false,
    );
    out
}

/// The first `task_bulk_edit` row refused for orchestration recovery (CL-779).
fn bulk_recovery_row(details: &Value) -> Option<&Value> {
    details["rows"]
        .as_array()?
        .iter()
        .find(|row| row["code"] == RECOVERY_CODE)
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
        let details = json!({"triage_id": "triage-1", "expected_revision": 7,
            "orchestrator_session_id": "session-1"});
        let code = "TRIAGE_ORCHESTRATION_RECOVERY_REQUIRED";
        for (tool, action_name) in [
            ("group_membership", "add"),
            ("group_membership", "remove"),
            ("task_create", "add"),
        ] {
            let args = json!({"project_id": "proj-1", "group_id": "TRI-T1", "action": action_name});
            let next = dispatch(&hint(tool, &args), code, &details, &Value::Null).unwrap();
            assert_eq!(next["tool"], "triage_orchestrate");
            assert_eq!(next["kind"], "command");
            assert_eq!(
                next["arguments"],
                json!({"project_id": "proj-1", "triage_id": "triage-1", "expected_revision": 7,
                    "action": "resume", "reason": RESUME_REASON})
            );
        }
        let args = json!({"project_id": "proj-1", "group_id": "TRI-T1", "action": "add"});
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

    #[test]
    fn bulk_conflict_with_a_recovery_row_points_at_its_resume() {
        let args = json!({"project_id": "proj-1", "preview": false,
            "changes": {"kind": "triage", "triage_id": "TRI-T1", "action": "add"},
            "tasks": [{"task_id": "TRI-1", "expected_revision": 2, "expected_membership": "m"}]});
        let resume = json!({"project_id": "proj-1", "triage_id": "triage-1",
            "expected_revision": 7, "action": "resume", "reason": RESUME_REASON});
        // The exact shape phases::run returns: every row, with the store's recovery fields.
        let details = json!({"affected_count": 1, "rows": [
            {"task_id": "task-0", "key": "TRI-0", "current_revision": 3, "eligible": true},
            {"task_id": "task-1", "key": "TRI-1", "current_revision": 2, "eligible": false,
             "row": 1, "code": RECOVERY_CODE, "reason": "resume first", "next_step": "resume",
             "current_membership": "m", "triage_id": "triage-1",
             "orchestrator_session_id": "session-1", "expected_revision": 7,
             "resume_command": {"method": "triage_orchestrate", "arguments": resume}}]});
        for action_name in ["add", "remove"] {
            let mut action_args = args.clone();
            action_args["changes"]["action"] = json!(action_name);
            let bulk = hint("task_bulk_edit", &action_args);
            let next = dispatch(&bulk, "BULK_CONFLICT", &details, &Value::Null).unwrap();
            assert_eq!(next["tool"], "triage_orchestrate");
            assert_eq!(next["arguments"], resume);
        }
        let bulk = hint("task_bulk_edit", &args);
        let other = json!({"affected_count": 0, "rows": [{"task_id": "task-1", "eligible": false,
            "row": 0, "code": "MEMBERSHIP_CONFLICT", "reason": "r", "next_step": "n"}]});
        let generic = dispatch(&bulk, "BULK_CONFLICT", &other, &Value::Null).unwrap();
        assert_ne!(generic["tool"], "triage_orchestrate");
    }
}
