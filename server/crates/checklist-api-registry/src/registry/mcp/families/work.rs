use super::{Tool, json, read_roles, worker_read};

pub(super) fn extend(tools: &mut Vec<Tool>) {
    authority(tools);
    recovery(tools);
    transfers(tools);
    submission(tools);
    reviews(tools);
    verdicts(tools);
    review_evidence(tools);
    findings(tools);
    batches(tools);
}

fn authority(tools: &mut Vec<Tool>) {
    let pickup = ["worker", "reviewer", "orchestrator"];
    tools.extend([
        Tool::read("my_work", &["project_id", "limit", "cursor", "include_suggestions"], &[])
            .with_actions(read_roles(worker_read("my_work"), pickup)),
        Tool::read("work_resume", &["project_id", "task_id", "triage_id", "attempt_id", "expected_revision", "expected_policy_revision"], &["project_id"])
            .with_actions(read_roles(worker_read("work_resume"), pickup)),
        Tool::read("triage_overview", &["project_id", "triage_id"], &["project_id", "triage_id"])
            .with_actions(read_roles(worker_read("triage_overview"), pickup)),
        Tool::read("triage_parallel_suggest", &["project_id", "triage_id"], &["project_id", "triage_id"])
            .with_actions(read_roles(worker_read("triage_parallel_suggest"), pickup)),
        Tool::read("triage_outcome", &["project_id", "triage_id"], &["project_id", "triage_id"])
            .with_actions(read_roles(worker_read("triage_outcome"), pickup)),
        Tool::read("work_wait_list", &["project_id"], &["project_id"])
            .with_actions(read_roles(worker_read("work_wait_list"), pickup)),
        Tool::read("work_reservations_preview", &["project_id"], &["project_id"])
            .with_actions(read_roles(worker_read("work_reservations_preview"), pickup)),
        Tool::read("work_handoff_prepare", &["project_id"], &["project_id"])
            .with_actions(read_roles(worker_read("work_handoff_prepare"), pickup)),
        Tool::read("task_find_related", &["project_id"], &["project_id"])
            .with_actions(read_roles(worker_read("task_find_related"), pickup)),
        Tool::workflow("work_wait_record", &[]),
        Tool::read("source_execution_get", &["project_id", "execution_id"], &["project_id", "execution_id"]).roles(&["worker", "reviewer"]),
        Tool::read("work_health_get", &["project_id", "task_id"], &["project_id", "task_id"]).roles(&["worker", "reviewer"]),
        Tool::workflow("work_health_respond", &[]).roles(&["worker", "reviewer"]),
        // The catalog supplies the shared fields. Keep the older admitted aliases.
        Tool::workflow("work_claim", &["key"]).roles(&["worker", "reviewer"]),
        Tool::workflow("work_checkpoint", &[]).roles(&["worker", "reviewer"]),
        Tool::workflow("work_release", &[]).roles(&["worker", "reviewer"]),
    ]);
}

fn recovery(tools: &mut Vec<Tool>) {
    tools.extend([
        Tool::workflow("work_takeover", &["key", "direction_cursor"])
            .roles(&["worker", "reviewer"]),
        Tool::command(
            "work_recover",
            &["task_id", "expected_revision"],
            &["key", "reason"],
        )
        .roles(&["worker", "reviewer"]),
        Tool::command(
            "work_scope_adjust",
            &["attempt_id", "claim_token", "expected_revision"],
            &["file_scopes", "lane_scopes", "reason"],
        )
        .roles(&["worker", "reviewer"]),
    ]);
}

fn transfers(tools: &mut Vec<Tool>) {
    let claim = &["attempt_id", "claim_token", "expected_revision"];
    let scopes = &[
        "recipient_session_id",
        "reason",
        "file_scopes",
        "lane_scopes",
    ];
    tools.extend([
        Tool::command("work_handoff_offer", claim, scopes),
        Tool::command("work_delegate", claim, scopes),
        Tool::command(
            "work_handoff_accept",
            &["handoff_id"],
            &["expected_revision"],
        ),
        Tool::write(
            "work_handoff",
            &["command_id", "project_id", "action", "offer_id", "expected_revision", "reason"],
            &["project_id", "action", "offer_id", "expected_revision", "reason"],
        )
        .property("action", json!({"enum":["withdraw"],"type":"string"}))
        .property("expected_revision", json!({"minimum":1,"type":"integer"}))
        .property("reason", json!({"maxLength":4000,"type":"string"}))
        .described(
            "Withdraw your offered handoff: action=withdraw with offer_id, its expected_revision and a reason. Offer and accept use work_handoff_offer and work_handoff_accept.",
        ),
        Tool::command(
            "work_child_accept",
            &["delegation_id"],
            &["expected_revision"],
        ),
    ]);
}

fn submission(tools: &mut Vec<Tool>) {
    tools.extend([
        Tool::read("work_submit_prepare", &["project_id", "task_id", "attempt_id"], &["project_id", "task_id"]),
        Tool::read("work_validate", &["project_id", "operation", "payload"], &["project_id", "operation", "payload"]).property("payload", json!({"type":"object"}))
            .with_actions(read_roles(worker_read("work_validate"), ["worker", "reviewer"])),
        Tool::workflow("work_submit", &["task_id", "manifest_id", "summary"]),
        Tool::workflow("task_complete", &[]),
    ]);
}

fn reviews(tools: &mut Vec<Tool>) {
    let target = &[
        "project_id",
        "review_request_id",
        "task_id",
        "target_manifest_id",
        "gate",
    ];
    let prepare = [target.as_slice(), &["provider"]].concat();
    tools.extend([
        Tool::read("review_context", target, target).with_actions(read_roles(
            worker_read("review_context"),
            ["worker", "reviewer"],
        )),
        Tool::read("review_prepare", &prepare, &prepare).with_actions(read_roles(
            worker_read("review_prepare"),
            ["worker", "reviewer"],
        )),
        Tool::read("review_prepare_assessment", &["project_id", "task_id", "attempt_id", "review_request_id", "target_manifest_id", "gate"], &["project_id", "task_id"])
            .with_actions(read_roles(worker_read("review_prepare_assessment"), ["worker", "reviewer"])),
        Tool::read(
            "review_batch_inputs",
            &["project_id", "triage_id"],
            &["project_id", "triage_id"],
        )
        .with_actions(read_roles(
            worker_read("review_batch_inputs"),
            ["worker", "reviewer"],
        )),
    ]);
}

fn verdicts(tools: &mut Vec<Tool>) {
    tools.extend([
        Tool::workflow(
            "review_request",
            &[
                "task_id",
                "manifest_id",
                "gate",
                "expected_revision",
                "direction_cursor",
            ],
        ),
        Tool::workflow(
            "review_record",
            &[
                "review_request_id",
                "attempt_id",
                "claim_token",
                "expected_revision",
                "manifest_id",
                "gate",
                "verdict",
                "reason",
                "blocked_on",
                "direction_cursor",
                "findings",
            ],
        )
        .roles(&["reviewer"]),
    ]);
}

fn review_evidence(tools: &mut Vec<Tool>) {
    tools.extend([
        Tool::command(
            "review_draft_save",
            &["attempt_id", "claim_token"],
            &[
                "review_request_id",
                "target_manifest_id",
                "gate",
                "reason",
                "findings",
                "evidence",
                "verdict",
                "expected_revision",
            ],
        )
        .roles(&["reviewer"]),
        Tool::command(
            "review_draft_submit",
            &["attempt_id", "claim_token"],
            &[
                "review_request_id",
                "target_manifest_id",
                "gate",
                "expected_revision",
            ],
        ),
        Tool::command(
            "review_evidence_add",
            &["attempt_id", "claim_token", "title", "body"],
            &[
                "review_request_id",
                "target_manifest_id",
                "gate",
                "expected_revision",
            ],
        )
        .roles(&["reviewer"]),
    ]);
}

fn batches(tools: &mut Vec<Tool>) {
    tools.extend([
        Tool::read("batch_list", &["project_id", "triage_id"], &["project_id"])
            .roles(&["worker", "reviewer"]),
        Tool::read(
            "batch_get",
            &["project_id", "batch_id"],
            &["project_id", "batch_id"],
        )
        .roles(&["worker", "reviewer"]),
        Tool::command(
            "batch_prepare",
            &["phase"],
            &["members", "triage_id", "direction_cursor", "reason"],
        )
        .roles(&["worker", "reviewer"]),
        Tool::command(
            "batch_claim",
            &["batch_id", "expected_revision"],
            &["direction_cursor"],
        )
        .roles(&["worker", "reviewer"]),
        Tool::command(
            "batch_discard",
            &["batch_id", "expected_revision"],
            &["reason"],
        ),
        Tool::command(
            "batch_release",
            &["batch_id", "expected_revision"],
            &["reason"],
        )
        .roles(&["worker", "reviewer"]),
        Tool::command(
            "batch_submit",
            &["batch_id", "expected_revision"],
            &["members"],
        ),
        Tool::command(
            "batch_review_record",
            &["batch_id", "expected_revision"],
            &["members"],
        )
        .roles(&["reviewer"]),
        Tool::command(
            "batch_complete_passing",
            &["batch_id", "expected_revision"],
            &["members"],
        ),
        Tool::command(
            "batch_retriage_remaining",
            &["batch_id", "expected_revision"],
            &["triage_id", "members"],
        ),
    ]);
}

fn findings(tools: &mut Vec<Tool>) {
    tools.extend([
        Tool::workflow("finding_severity_set", &["finding_id", "expected_revision", "reason", "severity"])
            .described("Change an open finding's severity between blocking and advice (older severities count as blocking) with a reason. Allowed for the finding's reviewer, the current reviewer of its gate, or the owner. The change and its reason stay in the finding's severity_history.")
            .roles(&["worker", "reviewer"])
            .property("severity", json!({"type":"string","enum":["advice","blocker","blocking","critical","high","info","low","major","minor","normal"]})),
        Tool::workflow("finding_waive", &["finding_id", "expected_revision", "reason"])
            .described("Record a reasoned waiver with caller provenance. Agent callers create agent waivers, never owner approvals. Requires allowed agent_rule_changes.")
            .roles(&["worker", "reviewer"]),
        Tool::workflow("release_set_complete", &["expected_revision", "expected_task_revisions", "release_set"])
            .described("Complete every ticket held for one release set. Each ticket passes its normal fresh completion checks; the set completes together or not at all. Reuse the original command_id for replay.")
            .property("expected_task_revisions", json!({"type":"object"})),
    ]);
}
