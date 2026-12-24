//! Cause-specific `STALE_CLAIM` MCP recovery next-action templates (CL-839).

use super::{
    agent_judgment, attach_template_metadata, command_tpl, recover_action, set_revision_or_missing,
    takeover_action, work_resume_read,
};
use crate::mcp::recovery::{
    CallHint,
    builders::{
        action, scoped_list, scoped_project_list_or_tasks, scoped_task_args, task_context_action,
        task_selector,
    },
    targets::{current_revision, safe_id},
};
use serde_json::Value;

pub(super) fn stale_claim_next_action(hint: &CallHint<'_>, details: &Value) -> Option<Value> {
    let Some(project) = safe_id(&hint.args["project_id"]) else {
        return Some(scoped_project_list_or_tasks(hint.args));
    };
    let task = task_selector(hint.args, details, None);
    let attempt = safe_id(&hint.args["attempt_id"]);
    match details["stale_reason"].as_str() {
        Some("another_holder") => Some(stale_another_holder(project, task, details)),
        Some("same_conversation_new_session") => Some(stale_takeover_read(
            project,
            task,
            attempt,
            details,
            "An earlier session or generation of your same conversation holds this active claim; inspect work_resume and recover it via work_takeover with a reason.",
        )),
        Some("ended_attempt") => Some(stale_ended_attempt(project, task, attempt, details)),
        Some("stale_token") => Some(stale_takeover_read(
            project,
            task,
            attempt,
            details,
            "Your current session still holds this claim, but claim_token is stale or rotated; retry with your current claim_token or inspect work_resume and recover via work_takeover.",
        )),
        _ => Some(stale_takeover_read(
            project,
            task,
            attempt,
            details,
            "Claim credentials were missing, stale, or rotated; inspect work_resume before deciding whether to retry with local claim_token or recover via work_takeover.",
        )),
    }
}

fn stale_another_holder(project: &str, task: Option<&str>, details: &Value) -> Value {
    let Some(tid) = task else {
        return scoped_list(
            "task_list",
            project,
            "Another holder owns the active claim; list tickets to locate the task and inspect its holder.",
        );
    };
    let owner_held = details["holder_is_owner"] == true;
    let desc = if owner_held {
        "Read task_context; this active claim is held by the owner and cannot be taken over by an agent."
    } else {
        "Another session holds this active claim; read task_context to coordinate before deciding whether a reasoned work_takeover is warranted."
    };
    let judge = if owner_held {
        "The owner holds this active claim; inspect task_context and do not take it over."
    } else {
        "Another holder owns this active claim; inspect task_context before deciding whether to coordinate or take over with a reason."
    };
    let mut read = task_context_action(project, tid, desc);
    let next_read = read.clone();
    attach_template_metadata(
        &mut read,
        next_read,
        None,
        Vec::new(),
        agent_judgment(judge),
        true,
    );
    read
}

fn stale_takeover_read(
    project: &str,
    task: Option<&str>,
    attempt: Option<&str>,
    details: &Value,
    judgment: &str,
) -> Value {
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
        agent_judgment(judgment),
        true,
    );
    read
}

fn stale_ended_attempt(
    project: &str,
    task: Option<&str>,
    attempt: Option<&str>,
    details: &Value,
) -> Value {
    let Some(tid) = task else {
        return scoped_list(
            "task_list",
            project,
            "This attempt already ended; list tickets in this project to inspect current ticket status.",
        );
    };
    let mut read = work_resume_read(project, tid, attempt);
    let next_read = read.clone();
    let (tpl, miss, reason) = ended_attempt_follow_up(project, tid, details);
    attach_template_metadata(
        &mut read,
        next_read,
        tpl,
        miss,
        agent_judgment(reason),
        true,
    );
    read
}

fn ended_attempt_follow_up(
    project: &str,
    tid: &str,
    details: &Value,
) -> (Option<Value>, Vec<Value>, &'static str) {
    if details["same_store"] == false && details["attempt_state"] == "active" {
        let rec = recover_action(project, tid);
        let miss = rec["missing_inputs"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        return (
            Some(rec["action_template"].clone()),
            miss,
            "Attempt belongs to a prior store generation; inspect work_resume and recover it via work_recover with stopped-work evidence.",
        );
    }
    let open = details["current_attempt_id"].is_null()
        && matches!(
            details["ticket_status_category"].as_str(),
            Some("queued" | "blocked")
        );
    if open {
        let (tpl, miss) =
            fresh_claim_template(project, tid, current_revision("STALE_CLAIM", details));
        return (
            Some(tpl),
            miss,
            "This attempt already ended and the ticket is unclaimed; inspect work_resume and call work_claim if work should continue.",
        );
    }
    (
        None,
        Vec::new(),
        "This attempt already ended; inspect work_resume or task_context before taking any further action.",
    )
}

fn fresh_claim_template(project: &str, task: &str, rev: Option<i64>) -> (Value, Vec<Value>) {
    let mut args = scoped_task_args(project, task);
    let mut miss = Vec::new();
    set_revision_or_missing(
        &mut args,
        &mut miss,
        rev,
        "work_resume.task.revision",
        "Read the current task revision from work_resume or task_context.",
    );
    let cmd = action(
        "work_claim",
        "command",
        args,
        "Start a fresh claim with work_claim using the current expected_revision as a new intent.",
    );
    (command_tpl(&cmd, true), miss)
}
