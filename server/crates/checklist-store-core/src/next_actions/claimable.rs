//! Claimable-work recommendation enrichers (`eligible_reviews`, `planned_assignments`,
//! `eligible_suggestions`) (CL-722).

use super::capabilities::CallerCapabilities;
use super::model::{
    Advice, command_template, judgment, missing, pick_read, safe_str, try_review_context,
    try_task_context, try_work_resume_task,
};
use serde_json::{Value, json};

pub(super) fn enrich_claimable(
    item: &mut Value,
    is_review: bool,
    pickup_eligible: bool,
    caps: &CallerCapabilities,
) {
    let project = safe_str(&item["project_id"]);
    let task_id = safe_str(&item["task_id"]);
    let next_read = claimable_read(item, project, task_id, is_review, caps);
    if !pickup_eligible {
        Advice::read_only(
            next_read,
            judgment(
                true,
                "agent",
                "Inspect task_context to see which readiness items or required prerequisites block claiming.",
            ),
        )
        .apply(item);
        return;
    }
    let (action_template, missing_inputs, direct_command) =
        claim_template(item, project, task_id, is_review, caps);
    let reason = match (is_review, action_template.is_some()) {
        (true, true) => {
            "Inspect review_context or confirm independent reviewer eligibility before claiming this review request."
        }
        (true, false) => {
            "Inspect review_context or task_context; current session roles or grants do not permit claiming this review request."
        }
        (false, true) => {
            "Read task_context to verify scope and acceptance before claiming this ready ticket."
        }
        (false, false) => {
            "Read task_context; current session roles or grants do not permit claiming this implementation ticket."
        }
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

fn claimable_read(
    item: &Value,
    project: Option<&str>,
    task_id: Option<&str>,
    is_review: bool,
    caps: &CallerCapabilities,
) -> Value {
    if is_review {
        pick_read(
            caps,
            project,
            &[
                try_review_context(item, "Read review target and evidence before claiming."),
                try_task_context(
                    project,
                    task_id,
                    false,
                    "Read ticket context and review requests.",
                ),
            ],
            "Inspect active session scope and grants.",
        )
    } else {
        pick_read(
            caps,
            project,
            &[
                try_task_context(
                    project,
                    task_id,
                    false,
                    "Read ticket brief, acceptance, and prerequisites before claiming.",
                ),
                try_work_resume_task(project, task_id, None, "Inspect ticket claim state."),
            ],
            "Inspect active session scope and grants.",
        )
    }
}

fn claim_template(
    item: &Value,
    project: Option<&str>,
    task_id: Option<&str>,
    is_review: bool,
    caps: &CallerCapabilities,
) -> (Option<Value>, Vec<Value>, bool) {
    let (Some(project), Some(task_id)) = (project, task_id) else {
        return (None, Vec::new(), false);
    };
    if !caps.permits_for_phase(Some(project), "work_claim", is_review) {
        return (None, Vec::new(), false);
    }
    let existing = &item["next_action"]["arguments"];
    let mut args = json!({
        "project_id": project,
        "task_id": task_id,
        "phase": if is_review { "review" } else { "implementation" },
    });
    let mut miss = Vec::new();
    let rev = existing["expected_revision"]
        .as_i64()
        .or_else(|| item["task_revision"].as_i64())
        .filter(|&r| r >= 0);
    if let Some(r) = rev {
        args["expected_revision"] = json!(r);
    } else {
        miss.push(missing(
            "expected_revision",
            "prior_read",
            "task_context.task.revision",
            "Read the current task revision from task_context before claiming.",
        ));
    }
    if let Some(pol) = existing["policy_revision"].as_i64().filter(|&r| r >= 0) {
        args["policy_revision"] = json!(pol);
    }
    if is_review {
        attach_review_claim_fields(item, &mut args, &mut miss);
    }
    let complete = miss.is_empty();
    let desc = if is_review {
        "Claim this open independent review request."
    } else {
        "Claim this ready ticket for implementation."
    };
    let tpl = command_template("work_claim", args, complete, !complete, desc);
    (Some(tpl), miss, complete)
}

fn attach_review_claim_fields(item: &Value, args: &mut Value, miss: &mut Vec<Value>) {
    for (field, source) in [
        ("review_request_id", "task_context.open_review_requests"),
        ("target_manifest_id", "task_context.open_review_requests"),
        ("gate", "task_context.open_review_requests"),
    ] {
        if let Some(val) = safe_str(&item[field]) {
            args[field] = json!(val);
        } else {
            miss.push(missing(
                field,
                "prior_read",
                source,
                "Read the exact open review target field from task_context.",
            ));
        }
    }
}
