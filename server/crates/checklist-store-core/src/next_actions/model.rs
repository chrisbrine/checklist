//! Shared JSON builders for callable reads, command templates, missing inputs,
//! and judgment metadata (CL-722).

use super::capabilities::CallerCapabilities;
use serde_json::{Map, Value, json};

pub(super) struct Advice {
    pub(super) next_read: Value,
    pub(super) action_template: Option<Value>,
    pub(super) missing_inputs: Vec<Value>,
    pub(super) judgment_needed: Value,
    pub(super) direct_command: bool,
}

impl Advice {
    pub(super) fn read_only(next_read: Value, judgment_needed: Value) -> Self {
        Self {
            next_read,
            action_template: None,
            missing_inputs: Vec::new(),
            judgment_needed,
            direct_command: false,
        }
    }

    pub(super) fn apply(self, item: &mut Value) {
        let next_action = match (&self.action_template, self.direct_command) {
            (Some(template), true) => template.clone(),
            _ => self.next_read.clone(),
        };
        item["next_action"] = next_action;
        item["next_read"] = self.next_read;
        item["action_template"] = self.action_template.unwrap_or(Value::Null);
        item["missing_inputs"] = Value::Array(self.missing_inputs);
        item["judgment_needed"] = self.judgment_needed;
    }
}

pub(super) fn read_call(tool: &str, arguments: Value, description: &str) -> Value {
    json!({
        "tool": tool,
        "kind": "read",
        "callable": true,
        "arguments": arguments,
        "description": description,
    })
}

pub(super) fn service_info_read(description: &str) -> Value {
    read_call("service_info", json!({}), description)
}

/// Executable `my_work` continuation read carrying a sealed page cursor.
pub fn continuation_read(arguments: Value) -> Value {
    read_call(
        "my_work",
        arguments,
        "Continue the bounded my_work scan with the sealed cursor.",
    )
}

pub(super) fn command_template(
    tool: &str,
    arguments: Value,
    callable: bool,
    requires_prior_read: bool,
    description: &str,
) -> Value {
    json!({
        "tool": tool,
        "kind": "command",
        "callable": callable,
        "needs_agent_input": !callable,
        "requires_prior_read": requires_prior_read,
        "arguments": arguments,
        "description": description,
    })
}

pub(super) fn missing(field: &str, supplied_by: &str, source: &str, description: &str) -> Value {
    json!({
        "field": field,
        "supplied_by": supplied_by,
        "source": source,
        "description": description,
    })
}

pub(super) fn judgment(required: bool, owner_or_agent: &str, reason: &str) -> Value {
    json!({
        "required": required,
        "owner_or_agent": owner_or_agent,
        "reason": reason,
    })
}

pub(super) fn safe_str(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| {
        !s.is_empty()
            && s.len() <= 512
            && s.trim() == *s
            && !s.bytes().any(|b| b < 0x20 || b == 0x7f)
    })
}

pub(super) fn pick_read(
    caps: &CallerCapabilities,
    project: Option<&str>,
    candidates: &[Option<Value>],
    fallback_desc: &str,
) -> Value {
    for candidate in candidates.iter().flatten() {
        let allowed = candidate["tool"]
            .as_str()
            .is_some_and(|tool| caps.permits(project, tool));
        if allowed {
            return candidate.clone();
        }
    }
    service_info_read(fallback_desc)
}

fn scoped_task_read(
    tool: &str,
    project: Option<&str>,
    task_id: Option<&str>,
    extra: Option<(&str, &str)>,
    description: &str,
) -> Option<Value> {
    let (project, task_id) = (project?, task_id?);
    let mut args = Map::from_iter([
        ("project_id".into(), json!(project)),
        ("task_id".into(), json!(task_id)),
    ]);
    if let Some((key, val)) = extra {
        args.insert(key.into(), json!(val));
    }
    Some(read_call(tool, Value::Object(args), description))
}

pub(super) fn try_task_context(
    project: Option<&str>,
    task_id: Option<&str>,
    full: bool,
    description: &str,
) -> Option<Value> {
    let extra = full.then_some(("detail_level", "full"));
    scoped_task_read("task_context", project, task_id, extra, description)
}

pub(super) fn try_work_resume_task(
    project: Option<&str>,
    task_id: Option<&str>,
    attempt_id: Option<&str>,
    description: &str,
) -> Option<Value> {
    let extra = attempt_id.map(|att| ("attempt_id", att));
    scoped_task_read("work_resume", project, task_id, extra, description)
}

pub(super) fn try_work_resume_triage(
    project: Option<&str>,
    triage_id: Option<&str>,
    description: &str,
) -> Option<Value> {
    let (project, triage_id) = (project?, triage_id?);
    Some(read_call(
        "work_resume",
        json!({"project_id": project, "triage_id": triage_id}),
        description,
    ))
}

pub(super) fn try_review_context(item: &Value, description: &str) -> Option<Value> {
    let project = safe_str(&item["project_id"])?;
    let task_id = safe_str(&item["task_id"])?;
    let request_id = safe_str(&item["review_request_id"])?;
    let manifest_id = safe_str(&item["target_manifest_id"])?;
    let gate = safe_str(&item["gate"])?;
    Some(read_call(
        "review_context",
        json!({
            "project_id": project,
            "task_id": task_id,
            "review_request_id": request_id,
            "target_manifest_id": manifest_id,
            "gate": gate,
        }),
        description,
    ))
}

pub(super) fn try_triage_overview(
    project: Option<&str>,
    triage_id: Option<&str>,
    description: &str,
) -> Option<Value> {
    let (project, triage_id) = (project?, triage_id?);
    Some(read_call(
        "triage_overview",
        json!({"project_id": project, "triage_id": triage_id}),
        description,
    ))
}

pub(super) fn try_triage_list(
    project: Option<&str>,
    triage_id: Option<&str>,
    description: &str,
) -> Option<Value> {
    let project = project?;
    let mut args = Map::from_iter([
        ("project_id".into(), json!(project)),
        ("detail_level".into(), json!("full")),
    ]);
    if let Some(triage) = triage_id {
        args.insert("triage_id".into(), json!(triage));
    }
    Some(read_call("triage_list", Value::Object(args), description))
}

pub(super) fn try_policy_get(project: Option<&str>, description: &str) -> Option<Value> {
    let project = project?;
    Some(read_call(
        "policy_get",
        json!({"project_id": project}),
        description,
    ))
}

pub(super) fn try_session_inbox_project(project: Option<&str>, description: &str) -> Option<Value> {
    let project = project?;
    Some(read_call(
        "session_inbox",
        json!({"project_id": project}),
        description,
    ))
}

pub(super) fn try_human_request_get(
    project: Option<&str>,
    request_id: Option<&str>,
    description: &str,
) -> Option<Value> {
    let (project, request_id) = (project?, request_id?);
    Some(read_call(
        "human_request_get",
        json!({"project_id": project, "request_id": request_id}),
        description,
    ))
}

pub(super) fn try_cleanup_job_get(
    project: Option<&str>,
    cleanup_job_id: Option<&str>,
    description: &str,
) -> Option<Value> {
    let (project, cleanup_job_id) = (project?, cleanup_job_id?);
    Some(read_call(
        "cleanup_job_get",
        json!({"project_id": project, "cleanup_job_id": cleanup_job_id}),
        description,
    ))
}

pub(super) fn pick_human_request_read(
    item: &Value,
    project: Option<&str>,
    task_id: Option<&str>,
    prefer_inbox_second: bool,
    caps: &CallerCapabilities,
) -> Value {
    let req_id = safe_str(&item["request_id"]);
    let req_read = try_human_request_get(
        project,
        req_id,
        "Read the full human request form and owner response state.",
    );
    let task_read = try_task_context(
        project,
        task_id,
        false,
        "Inspect ticket context for this human request.",
    );
    let inbox_read =
        try_session_inbox_project(project, "Read scoped inbox updates for this owner request.");
    let candidates = if prefer_inbox_second {
        [req_read, inbox_read, task_read]
    } else {
        [req_read, task_read, inbox_read]
    };
    pick_read(
        caps,
        project,
        &candidates,
        "Inspect active session scope and grants.",
    )
}
