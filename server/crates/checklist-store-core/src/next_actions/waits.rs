//! Pure wait-row builders and wait recommendation enrichers (CL-722).

use super::capabilities::CallerCapabilities;
use super::model::{
    Advice, judgment, pick_human_request_read, pick_read, read_call, safe_str,
    try_session_inbox_project, try_task_context, try_work_resume_task,
};
use super::templates::{checkpoint_missing, checkpoint_template};
use serde_json::{Value, json};

/// Build `resource_wait` rows from active implementation claims holding a resource wait.
pub fn claim_wait_rows(claims: &[Value]) -> Vec<Value> {
    let mut out = Vec::new();
    for c in claims {
        let Some(res) = c["waiting_for_resource"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        out.push(json!({
            "kind": "resource_wait",
            "project_id": c["project_id"],
            "task_id": c["task_id"],
            "key": c["key"],
            "title": c["title"],
            "attempt_id": c["attempt_id"],
            "attempt_revision": c["attempt_revision"],
            "label": res,
            "responsible_role": "implementer",
            "reason": format!("Active claim is waiting on resource: {res}"),
        }));
    }
    out
}

/// Build `coordination_wait` rows from outgoing coordination wait projections.
pub fn coordination_wait_rows(outgoing: &[Value]) -> Vec<Value> {
    outgoing
        .iter()
        .map(|cw| {
            json!({
                "kind": "coordination_wait",
                "wait_id": cw["id"],
                "project_id": cw["project_id"],
                "task_id": cw["waiter"]["task_id"],
                "key": cw["waiter"]["key"],
                "title": cw["waiter"]["title"],
                "target": cw["target"],
                "release_event": cw["release_event"],
                "release_condition_met": cw["release_condition_met"],
                "responsible_role": cw["responsible_party"]["role"].as_str().unwrap_or("coordinator"),
                "responsible_party": cw["responsible_party"],
                "reason": cw["reason"],
            })
        })
        .collect()
}

pub(super) fn enrich_wait(item: &mut Value, caps: &CallerCapabilities) {
    let project = safe_str(&item["project_id"]);
    let task_id = safe_str(&item["task_id"]);
    let advice = match item["kind"].as_str() {
        Some("resource_wait") => wait_resource(item, project, task_id, caps),
        Some("coordination_wait") => wait_coordination(item, project, task_id, caps),
        Some("human_request") => wait_human_request(item, project, task_id, caps),
        _ => Advice::read_only(
            pick_read(
                caps,
                project,
                &[
                    try_task_context(project, task_id, false, "Inspect waiting ticket context."),
                    try_session_inbox_project(project, "Inspect scoped inbox."),
                ],
                "Inspect active session scope and grants.",
            ),
            judgment(
                true,
                "agent",
                "Inspect wait state via next_read before acting.",
            ),
        ),
    };
    advice.apply(item);
}

fn wait_resource(
    item: &Value,
    project: Option<&str>,
    task_id: Option<&str>,
    caps: &CallerCapabilities,
) -> Advice {
    let attempt_id = safe_str(&item["attempt_id"]);
    let next_read = pick_read(
        caps,
        project,
        &[
            try_task_context(
                project,
                task_id,
                false,
                "Inspect active claim and ticket context.",
            ),
            try_work_resume_task(
                project,
                task_id,
                attempt_id,
                "Inspect claim state and waits.",
            ),
        ],
        "Inspect active session scope and grants.",
    );
    let tpl = checkpoint_template(
        item,
        caps,
        false,
        "Clear or update this resource wait with your local claim_token, progress, and waits=[].",
    );
    let miss = if tpl.is_some() {
        checkpoint_missing(false)
    } else {
        Vec::new()
    };
    Advice {
        next_read,
        action_template: tpl,
        missing_inputs: miss,
        judgment_needed: judgment(
            true,
            "agent",
            "Check whether the waited resource is available, then call work_checkpoint with your local claim_token and progress to clear the wait.",
        ),
        direct_command: false,
    }
}

fn wait_coordination(
    item: &Value,
    project: Option<&str>,
    task_id: Option<&str>,
    caps: &CallerCapabilities,
) -> Advice {
    let wait_list = project.map(|p| {
        read_call(
            "work_wait_list",
            json!({"project_id": p}),
            "Inspect active coordination waits for your work.",
        )
    });
    let next_read = pick_read(
        caps,
        project,
        &[
            wait_list,
            try_task_context(project, task_id, false, "Inspect waiting ticket context."),
        ],
        "Inspect active session scope and grants.",
    );
    let j = if item["release_condition_met"] == true {
        judgment(
            true,
            "agent",
            "The coordination wait release condition is met; inspect work_wait_list and resume or release the wait.",
        )
    } else {
        judgment(
            false,
            "none",
            "Inspect coordination wait status with work_wait_list.",
        )
    };
    Advice::read_only(next_read, j)
}

fn wait_human_request(
    item: &Value,
    project: Option<&str>,
    task_id: Option<&str>,
    caps: &CallerCapabilities,
) -> Advice {
    let next_read = pick_human_request_read(item, project, task_id, true, caps);
    Advice::read_only(
        next_read,
        judgment(
            true,
            "owner",
            "Waiting on an owner answer to this blocking human request; agents cannot answer owner requests.",
        ),
    )
}
