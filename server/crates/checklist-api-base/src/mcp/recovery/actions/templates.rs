//! Claim and stale-claim MCP error recovery actions with explicit callable
//! `next_read`, `action_template`, `missing_inputs`, and `judgment_needed` (CL-722).

#[cfg(test)]
#[path = "templates_tests.rs"]
mod templates_tests;

use super::super::{
    CallHint,
    builders::{
        action, scoped_list, scoped_project_list_or_tasks, scoped_task_args, task_context_action,
        task_selector,
    },
    targets::{current_revision, safe_id},
};
use serde_json::{Map, Value, json};

pub(super) struct InputSpec<'a> {
    pub(super) field: &'a str,
    pub(super) supplied_by: &'a str,
    pub(super) source: &'a str,
    pub(super) description: &'a str,
}

impl InputSpec<'_> {
    pub(super) fn into_json(self) -> Value {
        json!({
            "field": self.field,
            "supplied_by": self.supplied_by,
            "source": self.source,
            "description": self.description,
        })
    }
}

pub(super) fn agent_judgment(reason: &str) -> Value {
    json!({"required": true, "owner_or_agent": "agent", "reason": reason})
}

pub(super) fn set_revision_or_missing(
    args: &mut Map<String, Value>,
    miss: &mut Vec<Value>,
    rev: Option<i64>,
    source: &str,
    description: &str,
) {
    if let Some(rev) = rev {
        args.insert("expected_revision".into(), json!(rev));
    } else {
        miss.push(
            InputSpec {
                field: "expected_revision",
                supplied_by: "prior_read",
                source,
                description,
            }
            .into_json(),
        );
    }
}

pub(super) fn command_tpl(cmd: &Value, requires_prior_read: bool) -> Value {
    json!({
        "tool": cmd["tool"],
        "kind": "command",
        "callable": false,
        "needs_agent_input": true,
        "requires_prior_read": requires_prior_read,
        "arguments": cmd["arguments"],
        "description": cmd["description"],
    })
}

pub(super) fn work_resume_read(project: &str, task: &str, attempt: Option<&str>) -> Value {
    let mut args = scoped_task_args(project, task);
    if let Some(att) = attempt {
        args.insert("attempt_id".into(), json!(att));
    }
    action(
        "work_resume",
        "read",
        args,
        "Read current claim holder, revision, and recovery options without leaking credentials.",
    )
}

pub(super) fn attach_template_metadata(
    target: &mut Value,
    next_read: Value,
    action_template: Option<Value>,
    missing_inputs: Vec<Value>,
    judgment_needed: Value,
    callable: bool,
) {
    target["callable"] = json!(callable);
    target["needs_agent_input"] = json!(!callable);
    target["next_read"] = next_read;
    target["action_template"] = action_template.unwrap_or(Value::Null);
    target["missing_inputs"] = Value::Array(missing_inputs);
    target["judgment_needed"] = judgment_needed;
}

pub(super) fn claim_next_action(hint: &CallHint<'_>, code: &str, details: &Value) -> Option<Value> {
    if code == "STALE_CLAIM" {
        return stale_claim_next_action(hint, details);
    }
    let project = safe_id(&hint.args["project_id"]);
    let task = task_selector(hint.args, details, None);
    let Some((project, task)) = project.zip(task) else {
        return Some(scoped_project_list_or_tasks(hint.args));
    };
    let self_held = code == "CLAIM_RECOVERY_REQUIRED" || details["holder_is_caller"] == true;
    let rec_tool = details["recovery_tool"].as_str();
    if self_held && matches!(rec_tool, Some("work_takeover") | None) {
        return Some(takeover_action(
            project,
            task,
            current_revision(code, details),
        ));
    }
    if rec_tool == Some("work_recover") {
        return Some(recover_action(project, task));
    }
    let mut read = task_context_action(
        project,
        task,
        "Read current claim holder and revision with task_context before deciding whether to call work_takeover with a reason as a new intent.",
    );
    let next_read = read.clone();
    attach_template_metadata(
        &mut read,
        next_read,
        None,
        Vec::new(),
        agent_judgment(
            "Inspect the active claim holder in task_context before deciding whether to coordinate or take over.",
        ),
        true,
    );
    Some(read)
}

fn takeover_action(project: &str, task: &str, rev: Option<i64>) -> Value {
    let mut args = scoped_task_args(project, task);
    let mut miss = vec![
        InputSpec {
            field: "reason",
            supplied_by: "agent",
            source: "agent_authored_takeover_reason",
            description: "Explain why you are recovering or taking over this claim.",
        }
        .into_json(),
    ];
    set_revision_or_missing(
        &mut args,
        &mut miss,
        rev,
        "work_resume.task.revision",
        "Read the current task revision from work_resume or task_context.",
    );
    let desc = "Recover your claim with work_takeover by supplying the current expected_revision and a reason as a new intent.";
    let mut out = action("work_takeover", "command", args, desc);
    let tpl = command_tpl(&out, true);
    attach_template_metadata(
        &mut out,
        work_resume_read(project, task, None),
        Some(tpl),
        miss,
        agent_judgment(
            "Confirm you are recovering your lost claim token or replacing a stopped holder, then supply a reason.",
        ),
        false,
    );
    out
}

fn recover_action(project: &str, task: &str) -> Value {
    let mut args = scoped_task_args(project, task);
    args.insert("action".into(), json!("confirm_stopped_revoke"));
    let desc = "Recover the prior-store claim with work_recover by adding expected_revision, observation_refs, file_state_refs, and reason as a new intent.";
    let mut out = action("work_recover", "command", args, desc);
    let tpl = command_tpl(&out, true);
    let specs = [
        (
            "expected_revision",
            "prior_read",
            "work_resume.task.revision",
            "Read the current task revision from work_resume.",
        ),
        (
            "observation_refs",
            "agent",
            "agent_collected_stopped_process_observations",
            "Provide verified stopped-holder observation references.",
        ),
        (
            "file_state_refs",
            "agent",
            "agent_collected_workspace_file_state",
            "Provide verified workspace file state references.",
        ),
        (
            "reason",
            "agent",
            "agent_authored_recovery_reason",
            "Provide a non-empty recovery reason.",
        ),
    ];
    let miss = specs
        .into_iter()
        .map(|(field, supplied_by, source, description)| {
            InputSpec {
                field,
                supplied_by,
                source,
                description,
            }
            .into_json()
        })
        .collect();
    attach_template_metadata(
        &mut out,
        work_resume_read(project, task, None),
        Some(tpl),
        miss,
        agent_judgment(
            "Verify the prior holder is stopped via work_resume and supply recovery evidence and reason.",
        ),
        false,
    );
    out
}

fn stale_claim_next_action(hint: &CallHint<'_>, details: &Value) -> Option<Value> {
    let Some(project) = safe_id(&hint.args["project_id"]) else {
        return Some(scoped_project_list_or_tasks(hint.args));
    };
    let task = task_selector(hint.args, details, None);
    let attempt = safe_id(&hint.args["attempt_id"]);
    let mut read = match task {
        Some(tid) => work_resume_read(project, tid, attempt),
        None => scoped_list(
            "task_list",
            project,
            "List tickets in this project to locate the active attempt and refresh claim state via work_resume.",
        ),
    };
    let (tpl, miss) = match task {
        Some(tid) => {
            let take = takeover_action(project, tid, current_revision("STALE_CLAIM", details));
            (
                Some(take["action_template"].clone()),
                take["missing_inputs"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default(),
            )
        }
        None => (None, Vec::new()),
    };
    let next_read = read.clone();
    attach_template_metadata(
        &mut read,
        next_read,
        tpl,
        miss,
        agent_judgment(
            "Claim credentials were missing, stale, or rotated; inspect work_resume before deciding whether to retry with local claim_token or recover via work_takeover.",
        ),
        true,
    );
    Some(read)
}
