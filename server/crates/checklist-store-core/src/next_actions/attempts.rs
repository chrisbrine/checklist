//! Active claim, review, pending-policy, returned-claim, and changed-generation
//! recommendation enrichers (CL-722).

use super::capabilities::CallerCapabilities;
use super::model::{
    Advice, judgment, pick_read, safe_str, try_policy_get, try_review_context, try_task_context,
    try_work_resume_task,
};
use super::templates::{
    checkpoint_missing, checkpoint_template, reclaim_template, review_record_template,
    takeover_template,
};
use serde_json::Value;

pub(super) fn enrich_active_attempt(item: &mut Value, caps: &CallerCapabilities) {
    let state = item["claim_state"].as_str().unwrap_or("active_claim");
    let pending_policy = item["pending_policy_revision"].as_i64().is_some();
    let advice = match (state, pending_policy) {
        ("changed_generation", _) => attempt_changed_generation(item, caps),
        ("returned_claim", _) => attempt_returned_claim(item, caps),
        (_, true) => attempt_pending_policy(item, caps),
        ("active_review", false) => attempt_active_review(item, caps),
        _ => attempt_active_claim(item, caps),
    };
    advice.apply(item);
}

fn attempt_changed_generation(item: &Value, caps: &CallerCapabilities) -> Advice {
    let (project, task_id, attempt_id) = ids_for_attempt(item);
    let next_read = pick_read(
        caps,
        project,
        &[
            try_work_resume_task(
                project,
                task_id,
                attempt_id,
                "Inspect claim state and recovery options after session authorization generation changed.",
            ),
            try_task_context(
                project,
                task_id,
                false,
                "Inspect current ticket and claim state.",
            ),
        ],
        "Inspect active session scope and authorization generation.",
    );
    let (action_template, missing_inputs) = takeover_template(item, caps);
    let reason = if action_template.is_some() {
        "Inspect work_resume after session authorization generation changed, then decide whether to recover the claim with work_takeover and a reason."
    } else {
        "Inspect work_resume after session authorization generation changed; current session roles or grants do not permit work_takeover for this phase."
    };
    Advice {
        next_read,
        action_template,
        missing_inputs,
        judgment_needed: judgment(true, "agent", reason),
        direct_command: false,
    }
}

fn attempt_returned_claim(item: &Value, caps: &CallerCapabilities) -> Advice {
    let (project, task_id, attempt_id) = ids_for_attempt(item);
    let next_read = pick_read(
        caps,
        project,
        &[
            try_work_resume_task(
                project,
                task_id,
                attempt_id,
                "Inspect returned implementation attempt and review findings before re-claiming.",
            ),
            try_task_context(
                project,
                task_id,
                true,
                "Inspect open review findings and task revision.",
            ),
        ],
        "Inspect active session scope and grants.",
    );
    let (action_template, missing_inputs) = reclaim_template(
        item,
        caps,
        "work_resume.policy_revision_or_policy_get.policy_revision",
        "Re-claim the returned implementation attempt without file_scopes to rotate claim_token.",
    );
    Advice {
        next_read,
        action_template,
        missing_inputs,
        judgment_needed: judgment(
            true,
            "agent",
            "Inspect work_resume and open review findings, then re-claim without scopes to obtain a fresh claim_token.",
        ),
        direct_command: false,
    }
}

fn attempt_pending_policy(item: &Value, caps: &CallerCapabilities) -> Advice {
    let (project, task_id, attempt_id) = ids_for_attempt(item);
    let next_read = pick_read(
        caps,
        project,
        &[
            try_task_context(
                project,
                task_id,
                false,
                "Read current task context and pending project policy rules.",
            ),
            try_policy_get(
                project,
                "Read current project policy and policy_revision before checkpointing and acknowledging.",
            ),
            try_work_resume_task(
                project,
                task_id,
                attempt_id,
                "Inspect claim state and pending policy revision.",
            ),
        ],
        "Inspect active session scope and grants.",
    );
    let tpl = checkpoint_template(
        item,
        caps,
        true,
        "Record a checkpoint with your local claim_token and progress, then call policy_acknowledge with your claim_token and reason.",
    );
    let miss = if tpl.is_some() {
        checkpoint_missing()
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
            "Review pending project policy changes via task_context or policy_get, record work_checkpoint with your local claim_token and progress, then call policy_acknowledge.",
        ),
        direct_command: false,
    }
}

fn attempt_active_review(item: &Value, caps: &CallerCapabilities) -> Advice {
    let (project, task_id, attempt_id) = ids_for_attempt(item);
    let next_read = pick_read(
        caps,
        project,
        &[
            try_review_context(
                item,
                "Read active review target, source capture, and evidence.",
            ),
            try_task_context(
                project,
                task_id,
                true,
                "Inspect task context and review request.",
            ),
            try_work_resume_task(
                project,
                task_id,
                attempt_id,
                "Inspect active review claim state.",
            ),
        ],
        "Inspect active session scope and grants.",
    );
    let (action_template, missing_inputs) = review_record_template(item, caps);
    Advice {
        next_read,
        action_template,
        missing_inputs,
        judgment_needed: judgment(
            true,
            "agent",
            "Inspect review_context and evidence, then record an independent review verdict with your local claim_token.",
        ),
        direct_command: false,
    }
}

fn attempt_active_claim(item: &Value, caps: &CallerCapabilities) -> Advice {
    let (project, task_id, attempt_id) = ids_for_attempt(item);
    let next_read = pick_read(
        caps,
        project,
        &[
            try_task_context(
                project,
                task_id,
                false,
                "Read current task context, acceptance, and revisions.",
            ),
            try_work_resume_task(
                project,
                task_id,
                attempt_id,
                "Inspect active claim state and recovery options.",
            ),
        ],
        "Inspect active session scope and grants.",
    );
    let tpl = checkpoint_template(
        item,
        caps,
        false,
        "Record checkpoint progress with your local claim_token and progress summary.",
    );
    let miss = if tpl.is_some() {
        checkpoint_missing()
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
            "Inspect task_context (or work_resume if claim credentials were lost) and decide whether to checkpoint, submit, or recover via work_takeover.",
        ),
        direct_command: false,
    }
}

fn ids_for_attempt(item: &Value) -> (Option<&str>, Option<&str>, Option<&str>) {
    (
        safe_str(&item["project_id"]),
        safe_str(&item["task_id"]),
        safe_str(&item["attempt_id"]),
    )
}
