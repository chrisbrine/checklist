//! Callable `next_read` and `cleanup_job_retry` template enrichment for
//! permanently failed cleanup jobs surfaced in `my_work` (CL-845).

use super::capabilities::CallerCapabilities;
use super::model::{
    Advice, command_template, judgment, missing, pick_read, safe_str, try_cleanup_job_get,
    try_session_inbox_project, try_task_context,
};
use serde_json::{Value, json};

pub(super) fn attention_failed_cleanup(
    item: &Value,
    project: Option<&str>,
    task_id: Option<&str>,
    caps: &CallerCapabilities,
) -> Advice {
    let job_id = safe_str(&item["cleanup_job_id"]);
    let agent_allowed = item["agent_rule_changes_allowed"] == true;
    let job_read = agent_allowed
        .then(|| {
            try_cleanup_job_get(
                project,
                job_id,
                "Inspect the failed cleanup job, its last_error_code, and remaining items before retrying.",
            )
        })
        .flatten();
    let task_read = try_task_context(
        project,
        task_id,
        false,
        "Inspect ticket context for the failed cleanup job.",
    );
    let inbox_read =
        try_session_inbox_project(project, "Inspect scoped inbox updates for this project.");
    let next_read = pick_read(
        caps,
        project,
        &[job_read, task_read, inbox_read],
        "Inspect active session scope and grants.",
    );
    if !agent_allowed {
        return Advice::read_only(
            next_read,
            judgment(
                true,
                "owner",
                "Project restricts cleanup actions to the owner (agent_rule_changes=owner_only); notify the owner to inspect via cleanup_job_get and retry via cleanup_job_retry.",
            ),
        );
    }
    let (action_template, missing_inputs) = retry_template(item, project, job_id, caps);
    let reason = if action_template.is_some() {
        "Inspect the failed cleanup job's last_error_code and confirm the underlying cause is resolved before retrying with cleanup_job_retry."
    } else {
        "Current session grants do not permit cleanup_job_retry; inspect the failure via next_read or escalate to an owner or worker with cleanup_job_retry."
    };
    Advice {
        next_read,
        action_template,
        missing_inputs,
        judgment_needed: judgment(true, "agent", reason),
        direct_command: false,
    }
}

fn retry_template(
    item: &Value,
    project: Option<&str>,
    job_id: Option<&str>,
    caps: &CallerCapabilities,
) -> (Option<Value>, Vec<Value>) {
    let (Some(project), Some(job_id)) = (project, job_id) else {
        return (None, Vec::new());
    };
    if !caps.permits(Some(project), "cleanup_job_retry") {
        return (None, Vec::new());
    }
    let mut args = json!({
        "project_id": project,
        "cleanup_job_id": job_id,
    });
    if let Some(rev) = item["revision"].as_i64().filter(|&r| r >= 0) {
        args["expected_revision"] = json!(rev);
        let tpl = command_template(
            "cleanup_job_retry",
            args,
            true,
            true,
            "Retry the failed cleanup job after confirming the underlying cause is resolved.",
        );
        return (Some(tpl), Vec::new());
    }
    let tpl = command_template(
        "cleanup_job_retry",
        args,
        false,
        true,
        "Retry the failed cleanup job after reading its current revision via cleanup_job_get.",
    );
    let miss = vec![missing(
        "expected_revision",
        "prior_read",
        "cleanup_job_get.revision",
        "Read the cleanup job revision before calling cleanup_job_retry.",
    )];
    (Some(tpl), miss)
}
