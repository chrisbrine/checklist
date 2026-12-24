//! Section dispatcher plus non-delivery attention and Triage coordination enrichers (CL-722).

use super::attempts::enrich_active_attempt;
use super::capabilities::CallerCapabilities;
use super::claimable::enrich_claimable;
use super::delivery::enrich_outstanding_reply;
use super::model::{
    Advice, command_template, judgment, missing, pick_human_request_read, pick_read, safe_str,
    try_task_context, try_triage_list, try_triage_overview, try_work_resume_task,
    try_work_resume_triage,
};
use super::templates::reclaim_template;
use super::waits::enrich_wait;
use serde_json::{Value, json};

/// Enrich every item in a named `my_work` section with callable `next_read`,
/// `action_template`, `missing_inputs`, `judgment_needed`, and safe `next_action`.
pub fn enrich_section(section: &str, items: &mut [Value], caps: &CallerCapabilities) {
    for item in items {
        match section {
            "active_claims" | "active_reviews" => enrich_active_attempt(item, caps),
            "answered_requests" | "returned_reviews" | "blocked_coworkers" | "failed_cleanups" => {
                enrich_attention_item(item, caps);
            }
            "coordination" => enrich_coordination(item, caps),
            "outstanding_replies" => enrich_outstanding_reply(item, caps),
            "eligible_reviews" => enrich_claimable(item, true, true, caps),
            "planned_assignments" => {
                let eligible = item["pickup_eligible"] == true;
                enrich_claimable(item, false, eligible, caps);
            }
            "eligible_suggestions" => enrich_claimable(item, false, true, caps),
            "waits" => enrich_wait(item, caps),
            _ => {}
        }
    }
}

fn enrich_attention_item(item: &mut Value, caps: &CallerCapabilities) {
    let project = safe_str(&item["project_id"]);
    let task_id = safe_str(&item["task_id"]);
    let advice = match item["kind"].as_str() {
        Some("answered_request") => attention_answered_request(item, project, task_id, caps),
        Some("returned_review") => attention_returned_review(item, project, task_id, caps),
        Some("failed_cleanup") => {
            super::cleanup::attention_failed_cleanup(item, project, task_id, caps)
        }
        _ => attention_blocked_coworker(project, task_id, caps),
    };
    advice.apply(item);
}

fn attention_answered_request(
    item: &Value,
    project: Option<&str>,
    task_id: Option<&str>,
    caps: &CallerCapabilities,
) -> Advice {
    let next_read = pick_human_request_read(item, project, task_id, false, caps);
    Advice::read_only(
        next_read,
        judgment(
            true,
            "agent",
            "Review the owner's answer and apply the decision to your work.",
        ),
    )
}

fn attention_returned_review(
    item: &Value,
    project: Option<&str>,
    task_id: Option<&str>,
    caps: &CallerCapabilities,
) -> Advice {
    let next_read = pick_read(
        caps,
        project,
        &[
            try_task_context(
                project,
                task_id,
                true,
                "Read full task context and open review findings before resuming rework.",
            ),
            try_work_resume_task(
                project,
                task_id,
                None,
                "Inspect claim state and returned review context.",
            ),
        ],
        "Inspect active session scope and grants.",
    );
    let (action_template, missing_inputs) = reclaim_template(
        item,
        caps,
        "task_context.source_revisions.policy_revision",
        "Claim or re-claim the ticket for rework after reading open review findings via task_context.",
    );
    Advice {
        next_read,
        action_template,
        missing_inputs,
        judgment_needed: judgment(
            true,
            "agent",
            "Read all open review findings in task_context before claiming or resuming rework.",
        ),
        direct_command: false,
    }
}

fn attention_blocked_coworker(
    project: Option<&str>,
    task_id: Option<&str>,
    caps: &CallerCapabilities,
) -> Advice {
    let next_read = pick_read(
        caps,
        project,
        &[
            try_task_context(
                project,
                task_id,
                false,
                "Inspect blocked coworker ticket context.",
            ),
            try_work_resume_task(
                project,
                task_id,
                None,
                "Inspect blocked ticket claim and wait state.",
            ),
        ],
        "Inspect active session scope and grants.",
    );
    Advice::read_only(
        next_read,
        judgment(
            true,
            "agent",
            "Inspect the blocked coworker ticket and decide whether to clear the wait, coordinate, or reprioritize.",
        ),
    )
}

fn enrich_coordination(item: &mut Value, caps: &CallerCapabilities) {
    if item["recovery_required"] != true {
        coordination_active(item, caps);
        return;
    }
    let project = safe_str(&item["project_id"]);
    let triage_id = safe_str(&item["triage_id"]);
    let next_read = pick_read(
        caps,
        project,
        &[
            try_work_resume_triage(
                project,
                triage_id,
                "Inspect Triage orchestration state after session authorization generation changed.",
            ),
            try_triage_overview(
                project,
                triage_id,
                "Read current Triage overview and revision.",
            ),
            try_triage_list(
                project,
                triage_id,
                "Read current Triage state and revision.",
            ),
        ],
        "Inspect active session scope and grants.",
    );
    let (action_template, missing_inputs, direct_command) =
        triage_resume_template(item, project, triage_id, caps);
    let reason = if action_template.is_some() {
        "Confirm this is the same conversation after session authorization generation changed before resuming Triage orchestration."
    } else {
        "Current session grants do not permit triage_orchestrate; inspect state via next_read or verify grants with service_info."
    };
    Advice {
        next_read,
        action_template,
        missing_inputs,
        judgment_needed: judgment(true, "agent", reason),
        direct_command,
    }
    .apply(item);
}

fn coordination_active(item: &mut Value, caps: &CallerCapabilities) {
    let project = safe_str(&item["project_id"]);
    let triage_id = safe_str(&item["triage_id"]);
    let next_read = pick_read(
        caps,
        project,
        &[
            try_triage_overview(
                project,
                triage_id,
                "Read compact overview of the orchestrated Triage.",
            ),
            try_triage_list(project, triage_id, "Read full Triage state and members."),
            try_work_resume_triage(project, triage_id, "Read Triage resume summary."),
        ],
        "Inspect active session scope and grants.",
    );
    Advice::read_only(
        next_read,
        judgment(false, "none", "Inspect the orchestrated Triage overview."),
    )
    .apply(item);
}

fn triage_resume_template(
    item: &Value,
    project: Option<&str>,
    triage_id: Option<&str>,
    caps: &CallerCapabilities,
) -> (Option<Value>, Vec<Value>, bool) {
    let (Some(project), Some(triage_id)) = (project, triage_id) else {
        return (None, Vec::new(), false);
    };
    if !caps.permits(Some(project), "triage_orchestrate") {
        return (None, Vec::new(), false);
    }
    let mut args = json!({
        "project_id": project,
        "triage_id": triage_id,
        "action": "resume",
        "reason": "Resume orchestration after session authorization generation changed",
    });
    if let Some(rev) = item["revision"].as_i64().filter(|&r| r >= 0) {
        args["expected_revision"] = json!(rev);
        let tpl = command_template(
            "triage_orchestrate",
            args,
            true,
            false,
            "Resume your own Triage orchestration after session authorization generation changed.",
        );
        return (Some(tpl), Vec::new(), true);
    }
    let tpl = command_template(
        "triage_orchestrate",
        args,
        false,
        true,
        "Resume Triage orchestration after reading its current revision.",
    );
    let miss = vec![missing(
        "expected_revision",
        "prior_read",
        "triage_overview.triage.revision",
        "Fetch the current Triage revision before calling triage_orchestrate.",
    )];
    (Some(tpl), miss, false)
}
