use super::{Tool, json, read_roles, worker_read};

const WR: &[&str] = &["worker", "reviewer"];
const REV: &[&str] = &["reviewer"];
const PICKUP: [&str; 3] = ["worker", "reviewer", "orchestrator"];

fn words(spec: &str) -> Vec<&str> {
    spec.split_whitespace().collect()
}

pub(super) fn extend(tools: &mut Vec<Tool>) {
    authority(tools);
    recovery_and_transfers(tools);
    submission_and_reviews(tools);
    verdicts_and_evidence(tools);
    findings(tools);
    batches(tools);
}

fn authority(tools: &mut Vec<Tool>) {
    let pickup_reads = "\
my_work|project_id limit cursor include_suggestions|
work_resume|project_id task_id triage_id attempt_id expected_revision expected_policy_revision context_versions|project_id
triage_overview|project_id triage_id|project_id triage_id
triage_parallel_suggest|project_id triage_id|project_id triage_id
triage_outcome|project_id triage_id|project_id triage_id
work_impact_preview|project_id|project_id paths
work_wait_list|project_id|project_id
work_reservations_preview|project_id|project_id
work_handoff_prepare|project_id|project_id
task_find_related|project_id|project_id";
    for row in pickup_reads.lines() {
        let [n, a, r]: [&str; 3] = row.split('|').collect::<Vec<_>>().try_into().unwrap();
        tools.push(
            Tool::read(n, &words(a), &words(r)).with_actions(read_roles(worker_read(n), PICKUP)),
        );
    }
    tools.extend([
        Tool::workflow("work_wait_record", &[]),
        Tool::read(
            "source_execution_get",
            &words("project_id execution_id"),
            &words("project_id execution_id"),
        )
        .roles(WR),
        Tool::read(
            "work_health_get",
            &words("project_id task_id"),
            &words("project_id task_id"),
        )
        .roles(WR),
        Tool::workflow("work_health_respond", &[]).roles(WR),
        Tool::workflow("work_claim", &["key"]).roles(WR),
        Tool::workflow("work_checkpoint", &[]).roles(WR),
        Tool::workflow("work_release", &[]).roles(WR),
    ]);
}

fn recovery_and_transfers(tools: &mut Vec<Tool>) {
    let claim = words("attempt_id claim_token expected_revision");
    let scopes = words("recipient_session_id reason file_scopes lane_scopes");
    let handoff = words("command_id project_id action offer_id expected_revision reason");
    tools.extend([
        Tool::workflow("work_takeover", &words("key direction_cursor")).roles(WR),
        Tool::command("work_recover", &words("task_id expected_revision"), &words("key reason")).roles(WR),
        Tool::command("work_scope_adjust", &claim, &words("file_scopes lane_scopes reason")).roles(WR),
        Tool::command("work_handoff_offer", &claim, &scopes),
        Tool::command("work_delegate", &claim, &scopes),
        Tool::command("work_handoff_accept", &["handoff_id"], &["expected_revision"]),
        Tool::write("work_handoff", &handoff, &handoff[1..])
            .property("action", json!({"enum":["withdraw"],"type":"string"}))
            .property("expected_revision", json!({"minimum":1,"type":"integer"}))
            .property("reason", json!({"maxLength":4000,"type":"string"}))
            .described("Withdraw your offered handoff: action=withdraw with offer_id, its expected_revision and a reason. Offer and accept use work_handoff_offer and work_handoff_accept."),
        Tool::command("work_child_accept", &["delegation_id"], &["expected_revision"]),
    ]);
}

fn submission_and_reviews(tools: &mut Vec<Tool>) {
    let target = "project_id review_request_id task_id target_manifest_id gate";
    let prepare = "project_id review_request_id task_id target_manifest_id gate provider";
    let assess = "project_id task_id attempt_id review_request_id target_manifest_id gate";
    tools.extend([
        Tool::read(
            "work_submit_prepare",
            &words("project_id task_id attempt_id"),
            &words("project_id task_id"),
        ),
        Tool::read(
            "work_validate",
            &words("project_id operation payload"),
            &words("project_id operation payload"),
        )
        .property("payload", json!({"type":"object"}))
        .with_actions(read_roles(
            worker_read("work_validate"),
            ["worker", "reviewer"],
        )),
        Tool::workflow(
            "work_submit",
            &words("task_id manifest_id summary external_note"),
        ),
        Tool::workflow("task_complete", &["external_note"]),
    ]);
    for (name, args, req) in [
        ("review_context", target, target),
        ("review_prepare", prepare, prepare),
        ("review_prepare_assessment", assess, "project_id task_id"),
        (
            "review_batch_inputs",
            "project_id triage_id",
            "project_id triage_id",
        ),
    ] {
        tools.push(
            Tool::read(name, &words(args), &words(req))
                .with_actions(read_roles(worker_read(name), ["worker", "reviewer"])),
        );
    }
}

fn verdicts_and_evidence(tools: &mut Vec<Tool>) {
    let base = words("attempt_id claim_token");
    let rev_opt = words("review_request_id target_manifest_id gate expected_revision");
    let draft_opt = words(
        "review_request_id target_manifest_id gate reason findings evidence verdict expected_revision",
    );
    let rec = words(
        "review_request_id attempt_id claim_token expected_revision manifest_id gate verdict reason blocked_on direction_cursor findings",
    );
    tools.extend([
        Tool::workflow(
            "review_request",
            &words("task_id manifest_id gate expected_revision direction_cursor"),
        ),
        Tool::workflow("review_record", &rec).roles(REV),
        Tool::command("review_draft_save", &base, &draft_opt).roles(REV),
        Tool::command("review_draft_submit", &base, &rev_opt),
        Tool::command(
            "review_evidence_add",
            &words("attempt_id claim_token title body"),
            &rev_opt,
        )
        .roles(REV),
    ]);
}

fn batches(tools: &mut Vec<Tool>) {
    let bid = words("batch_id expected_revision");
    tools.extend([
        Tool::read(
            "batch_list",
            &words("project_id triage_id"),
            &["project_id"],
        )
        .roles(WR),
        Tool::read(
            "batch_get",
            &words("project_id batch_id"),
            &words("project_id batch_id"),
        )
        .roles(WR),
    ]);
    for (name, req, opt, roles) in [
        (
            "batch_prepare",
            "phase",
            "members triage_id direction_cursor reason",
            Some(WR),
        ),
        ("batch_claim", "", "direction_cursor", Some(WR)),
        ("batch_discard", "", "reason", None),
        ("batch_release", "", "reason", Some(WR)),
        ("batch_submit", "", "members", None),
        ("batch_review_record", "", "members", Some(REV)),
        ("batch_complete_passing", "", "members", None),
        ("batch_retriage_remaining", "", "triage_id members", None),
    ] {
        let req_v = if req.is_empty() {
            bid.clone()
        } else {
            words(req)
        };
        let tool = Tool::command(name, &req_v, &words(opt));
        tools.push(if let Some(r) = roles {
            tool.roles(r)
        } else {
            tool
        });
    }
}

fn findings(tools: &mut Vec<Tool>) {
    tools.extend([
        Tool::workflow("finding_severity_set", &words("finding_id expected_revision reason severity"))
            .described("Change an open finding's severity between blocking and advice (older severities count as blocking) with a reason. Allowed for the finding's reviewer, the current reviewer of its gate, or the owner. The change and its reason stay in the finding's severity_history.")
            .roles(WR)
            .property("severity", json!({"type":"string","enum":["advice","blocker","blocking","critical","high","info","low","major","minor","normal"]})),
        Tool::workflow("finding_waive", &words("finding_id expected_revision reason"))
            .described("Record a reasoned waiver with caller provenance. Agent callers create agent waivers, never owner approvals. Requires allowed agent_rule_changes.")
            .roles(WR),
        Tool::workflow("release_set_complete", &words("expected_revision expected_task_revisions release_set"))
            .described("Complete every ticket held for one release set. Each ticket passes its normal fresh completion checks; the set completes together or not at all. Reuse the original command_id for replay.")
            .property("expected_task_revisions", json!({"type":"object"})),
    ]);
}
