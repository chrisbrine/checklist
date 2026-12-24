//! Reusable mutating command-template and missing-input builders (CL-722).

use super::capabilities::CallerCapabilities;
use super::model::{command_template, missing, safe_str};
use serde_json::{Value, json};

pub(super) fn checkpoint_missing(include_policy: bool) -> Vec<Value> {
    let mut out = vec![
        missing(
            "claim_token",
            "caller_session_state",
            "local_claim_state_or_work_resume",
            "Supply the claim_token from your local claim state; if lost, inspect work_resume and recover via work_takeover.",
        ),
        missing(
            "progress",
            "agent",
            "agent_authored_progress_summary",
            "Summarize your current work progress.",
        ),
    ];
    if include_policy {
        out.push(missing(
            "policy_revision",
            "prior_read",
            "policy_get.policy_revision_or_task_context.source_revisions.policy_revision",
            "Verify the pending project policy revision and rules before calling policy_acknowledge with a reason.",
        ));
    }
    out
}

pub(super) fn checkpoint_template(
    item: &Value,
    caps: &CallerCapabilities,
    prior_read: bool,
    desc: &str,
) -> Option<Value> {
    let project = safe_str(&item["project_id"])?;
    let attempt_id = safe_str(&item["attempt_id"])?;
    if !caps.permits(Some(project), "work_checkpoint") {
        return None;
    }
    let mut args = json!({"project_id": project, "attempt_id": attempt_id});
    if let Some(rev) = item["attempt_revision"].as_i64().filter(|&r| r >= 0) {
        args["expected_revision"] = json!(rev);
    }
    Some(command_template(
        "work_checkpoint",
        args,
        false,
        prior_read,
        desc,
    ))
}

fn attach_task_revision(
    item: &Value,
    args: &mut Value,
    miss: &mut Vec<Value>,
    source: &str,
    description: &str,
) {
    if let Some(rev) = item["task_revision"].as_i64().filter(|&r| r >= 0) {
        args["expected_revision"] = json!(rev);
    } else {
        miss.push(missing(
            "expected_revision",
            "prior_read",
            source,
            description,
        ));
    }
}

fn scoped_task_for<'a>(
    item: &'a Value,
    caps: &CallerCapabilities,
    tool: &str,
) -> Option<(&'a str, &'a str)> {
    let project = safe_str(&item["project_id"])?;
    let task_id = safe_str(&item["task_id"])?;
    caps.permits(Some(project), tool)
        .then_some((project, task_id))
}

pub(super) fn takeover_template(
    item: &Value,
    caps: &CallerCapabilities,
) -> (Option<Value>, Vec<Value>) {
    let Some((project, task_id)) = scoped_task_for(item, caps, "work_takeover") else {
        return (None, Vec::new());
    };
    let mut args = json!({"project_id": project, "task_id": task_id});
    let mut miss = vec![missing(
        "reason",
        "agent",
        "agent_authored_recovery_reason",
        "Explain why this session is recovering or taking over the active claim.",
    )];
    attach_task_revision(
        item,
        &mut args,
        &mut miss,
        "work_resume.task.revision",
        "Fetch the current task revision from work_resume or task_context.",
    );
    let tpl = command_template(
        "work_takeover",
        args,
        false,
        true,
        "Recover your claim after authorization generation changed by supplying a reason.",
    );
    (Some(tpl), miss)
}

pub(super) fn reclaim_template(
    item: &Value,
    caps: &CallerCapabilities,
    policy_source: &str,
    desc: &str,
) -> (Option<Value>, Vec<Value>) {
    let Some((project, task_id)) = scoped_task_for(item, caps, "work_claim") else {
        return (None, Vec::new());
    };
    let mut args = json!({"project_id": project, "task_id": task_id, "phase": "implementation"});
    let mut miss = Vec::new();
    attach_task_revision(
        item,
        &mut args,
        &mut miss,
        "task_context.task.revision",
        "Confirm the current task revision before claiming rework.",
    );
    miss.push(missing(
        "policy_revision",
        "prior_read",
        policy_source,
        "Confirm the current project policy revision before re-claiming.",
    ));
    (
        Some(command_template("work_claim", args, false, true, desc)),
        miss,
    )
}

pub(super) fn review_record_template(
    item: &Value,
    caps: &CallerCapabilities,
) -> (Option<Value>, Vec<Value>) {
    let (Some(project), Some(attempt_id), Some(req_id), Some(manifest), Some(gate)) = (
        safe_str(&item["project_id"]),
        safe_str(&item["attempt_id"]),
        safe_str(&item["review_request_id"]),
        safe_str(&item["target_manifest_id"]),
        safe_str(&item["gate"]),
    ) else {
        return (None, Vec::new());
    };
    if !caps.permits(Some(project), "review_record") {
        return (None, Vec::new());
    }
    let mut args = json!({
        "project_id": project,
        "review_request_id": req_id,
        "attempt_id": attempt_id,
        "manifest_id": manifest,
        "gate": gate,
    });
    let mut miss = vec![
        missing(
            "claim_token",
            "caller_session_state",
            "local_claim_state_or_work_resume",
            "Supply the claim_token from your active review claim.",
        ),
        missing(
            "verdict",
            "agent",
            "agent_review_assessment_after_review_context",
            "Determine the independent review verdict after checking evidence in review_context.",
        ),
        missing(
            "direction_cursor",
            "prior_read",
            "task_context.direction_cursor",
            "Pass the current direction_cursor from task_context.",
        ),
    ];
    attach_task_revision(
        item,
        &mut args,
        &mut miss,
        "review_context.task.revision",
        "Read the current task revision from review_context or task_context.",
    );
    let tpl = command_template(
        "review_record",
        args,
        false,
        true,
        "Record your independent review verdict with your local claim_token after inspecting review_context.",
    );
    (Some(tpl), miss)
}
