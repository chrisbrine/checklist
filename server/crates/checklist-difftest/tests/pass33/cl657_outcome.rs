//! PG 19 integration tests for CL-657 (`triage_outcome`).

use super::harness::{
    Mcp, PROJECT, Pass33Env, TASK_A1, TASK_A2, TASK_A3, TASK_A5_DONE, TRIAGE_A, Value, json,
};

const TASK_HELD: &str = "p33-657-held";
const TASK_RET: &str = "p33-657-ret";
const TASK_WAIT_REV: &str = "p33-657-wait-rev";
const TASK_BLK: &str = "p33-657-blk";
const TASK_UNBLK: &str = "p33-657-unblk";
const TASK_REV_BLK: &str = "p33-657-rev-blk";
const TASK_NOT_RUN: &str = "p33-657-not-run";

pub(crate) async fn run(env: &Pass33Env, mcp_a: &mut Mcp, mcp_b: &mut Mcp) {
    let carried_sha = "b".repeat(64);
    setup_outcome_triage(env, mcp_a, mcp_b, &carried_sha).await;
    let first = verify_full_outcome(env, mcp_a, &carried_sha).await;
    let compact = env.ok(mcp_a, "triage_outcome", json!({
        "project_id":PROJECT,"triage_id":TRIAGE_A,"projection":"summary_v1"
    })).await;
    super::cl1075::compare_outcome(first.clone(), compact);
    let ret_mf = find_ticket(&first["tickets"], TASK_RET)["target"]["manifest_id"].as_str().unwrap().to_owned();
    verify_recheck_delta_and_cursor_fence(env, mcp_a, mcp_b, first["snapshot_cursor"].as_str().unwrap(), &ret_mf).await;
}

async fn setup_outcome_triage(env: &Pass33Env, mcp_a: &mut Mcp, mcp_b: &mut Mcp, carried_sha: &str) {
    env.ok(mcp_a, "triage_orchestrate", json!({
        "project_id": PROJECT, "action": "start", "triage_id": TRIAGE_A, "expected_revision": 1
    })).await;
    for (id, key, title, acc) in [
        (TASK_HELD, "SHARED-40", "Passed Held Ticket", json!(["Verify held"])),
        (TASK_RET, "SHARED-41", "Returned Ticket", json!(["Verify returned"])),
        (TASK_WAIT_REV, "SHARED-42", "Waiting Review Ticket", json!(["Verify waiting"])),
        (TASK_BLK, "SHARED-43", "Blocked Ticket", json!(["Verify blocked"])),
        (TASK_UNBLK, "SHARED-44", "Unblocked Dependent", json!(["Verify unblocked"])),
        (TASK_REV_BLK, "SHARED-45", "Reviewer Blocked Ticket", json!(["Verify rev blocked"])),
        (TASK_NOT_RUN, "SHARED-46", "Not Run Verdict Ticket", json!(["Verify not run"])),
    ] {
        env.seed_ready_ticket(PROJECT, id, key, title, acc).await;
    }
    sqlx::query(
        "UPDATE checklist.tickets SET details = '{\"acceptance\":[\"Item 0\",\"Item 1\"],\"acceptance_revision\":1}'::jsonb
         WHERE project_id=$1 AND id=$2",
    ).bind(PROJECT).bind(TASK_A5_DONE).execute(&env.fixture.pool).await.unwrap();
    for tid in [TASK_A1, TASK_A2, TASK_A5_DONE, TASK_HELD, TASK_RET, TASK_WAIT_REV, TASK_BLK, TASK_REV_BLK, TASK_NOT_RUN] {
        env.add_to_triage(mcp_a, PROJECT, TRIAGE_A, tid).await;
    }
    env.link_prereq(mcp_a, PROJECT, TASK_UNBLK, TASK_A5_DONE, true).await;
    env.link_prereq(mcp_a, PROJECT, TASK_BLK, TASK_RET, true).await;
    env.ok(mcp_a, "work_wait_record", json!({
        "project_id": PROJECT, "action": "register", "waiting_task_id": TASK_A3,
        "target_task_id": TASK_A5_DONE, "reason": "Waiting on A5 completion",
        "release_event": "completion", "responsible_party": {"kind": "role", "role": "implementer"}
    })).await;
    send_notice_for_event(env, mcp_a, TASK_A5_DONE, "blocker_change", "evt-a5-blk").await;
    complete_done_with_carried(env, mcp_a, mcp_b, carried_sha).await;
    setup_sibling_states(env, mcp_a, mcp_b).await;
    setup_reviewer_blocked_and_not_run(env, mcp_a, mcp_b).await;
}

async fn complete_done_with_carried(env: &Pass33Env, mcp_a: &mut Mcp, mcp_b: &mut Mcp, carried_sha: &str) {
    let (att, tok, _) = env.claim_ticket(mcp_a, PROJECT, TASK_A5_DONE, json!([]), json!([])).await;
    let (art, sha) = env.seed_managed_attachment(PROJECT, TASK_A5_DONE, &env.worker_a.issuer_id, ("done.md", "Done", json!({}))).await;
    let ctx = env.ok(mcp_a, "task_context", json!({"project_id": PROJECT, "task_id": TASK_A5_DONE})).await;
    let sub = env.ok(mcp_a, "work_submit", json!({
        "project_id": PROJECT, "attempt_id": att, "claim_token": tok,
        "expected_revision": ctx["task"]["revision"], "direction_cursor": ctx["direction_cursor"],
        "acceptance_revision": ctx["task"]["acceptance_revision"],
        "evidence_manifest": {"kind": "artifact", "artifact_refs": [{"artifact_id": art, "sha256": sha}], "checks": [{"name": "p33", "result": "passed"}]},
        "acceptance_evidence": [
            {"item": 0, "evidence_refs": [{"kind": "carried", "producer": "ci-runner", "target": "pass33-build", "sha256": carried_sha}]},
            {"item": 1, "limitation": "Live cluster soak deferred to staging."}
        ]
    })).await["data"].clone();
    let mf = sub["manifest_id"].as_str().unwrap();
    let rr = sub["review_request_ids"][0].as_str().unwrap();
    let (ratt, rtok) = env.claim_review(mcp_b, PROJECT, TASK_A5_DONE, rr, mf).await;
    env.record_pass_verdict(mcp_b, PROJECT, (TASK_A5_DONE, rr, mf), (&ratt, &rtok, &env.worker_b.issuer_id), None).await;
    let cur = env.ok(mcp_a, "task_get", json!({"project_id": PROJECT, "task_id": TASK_A5_DONE})).await;
    if cur["status_category"] != "done" {
        env.ok(mcp_a, "task_complete", json!({
            "project_id": PROJECT, "task_id": TASK_A5_DONE,
            "expected_revision": cur["revision"], "current_manifest_id": mf
        })).await;
    }
}

async fn setup_sibling_states(env: &Pass33Env, mcp_a: &mut Mcp, mcp_b: &mut Mcp) {
    let (h_att, h_tok, _) = env.claim_ticket(mcp_a, PROJECT, TASK_HELD, json!([]), json!([])).await;
    let (h_mf, h_rr, _) = env.submit_with_report(mcp_a, PROJECT, TASK_HELD, (&h_att, &h_tok), "Held pass").await;
    let (rh_att, rh_tok) = env.claim_review(mcp_b, PROJECT, TASK_HELD, &h_rr, &h_mf).await;
    env.record_pass_verdict(mcp_b, PROJECT, (TASK_HELD, &h_rr, &h_mf), (&rh_att, &rh_tok, &env.worker_b.issuer_id), Some("rs-657")).await;
    let (r_att, r_tok, _) = env.claim_ticket(mcp_a, PROJECT, TASK_RET, json!([]), json!([])).await;
    let (r_mf, r_rr, _) = env.submit_with_report(mcp_a, PROJECT, TASK_RET, (&r_att, &r_tok), "Ret sub").await;
    let (rr_att, rr_tok) = env.claim_review(mcp_b, PROJECT, TASK_RET, &r_rr, &r_mf).await;
    env.record_verdict(mcp_b, PROJECT, (TASK_RET, &r_rr, &r_mf), (&rr_att, &rr_tok, &env.worker_b.issuer_id), ("reject", None, Some("Fix edge case"))).await;
    let (w_att, w_tok, _) = env.claim_ticket(mcp_a, PROJECT, TASK_WAIT_REV, json!([]), json!([])).await;
    env.submit_with_report(mcp_a, PROJECT, TASK_WAIT_REV, (&w_att, &w_tok), "Wait rev").await;
    env.ok(mcp_a, "message_send", json!({
        "project_id": PROJECT, "task_id": TASK_A1, "body": "Please confirm rollout window.",
        "expects_reply": true, "recipient": {"kind": "session", "session_id": env.worker_b.issuer_id}
    })).await;
    let (a2_att, a2_tok, _) = env.claim_ticket(mcp_a, PROJECT, TASK_A2, json!([]), json!([])).await;
    env.ok(mcp_a, "work_handoff_offer", json!({
        "project_id": PROJECT, "attempt_id": a2_att, "claim_token": a2_tok,
        "target_session_id": env.worker_b.issuer_id, "summary": "Handoff for A2"
    })).await;
}

async fn verify_full_outcome(env: &Pass33Env, mcp_a: &mut Mcp, carried_sha: &str) -> Value {
    let out = env.ok(mcp_a, "triage_outcome", json!({"project_id": PROJECT, "triage_id": TRIAGE_A})).await;
    assert_outcome_summary(&out);
    assert_done_and_held_entries(&out, carried_sha);
    assert_unblocked_and_followups(&out);
    out
}

fn assert_outcome_summary(out: &Value) {
    assert_eq!(out["read_only"], true);
    assert_eq!(out["verdicts_manufactured"], 0);
    assert_eq!(out["completions_performed"], 0);
    assert_eq!(out["summary"]["done"], 1, "{out}");
    assert_eq!(out["summary"]["passed_but_held"], 1, "{out}");
    assert_eq!(out["summary"]["returned_for_implementation"], 1, "{out}");
    assert_eq!(out["summary"]["waiting_for_review"], 1, "{out}");
    assert_eq!(out["summary"]["blocked"], 2, "prereq-blocked + reviewer-blocked: {out}");
    assert!(out["summary"]["not_run"].as_u64().unwrap() >= 2, "{out}");
    assert_eq!(out["summary"]["accepted_closed"], 2);
}

fn assert_done_and_held_entries(out: &Value, carried_sha: &str) {
    let done = &out["buckets"]["done"][0];
    assert_eq!(done["task_id"], TASK_A5_DONE);
    assert!(done["target"]["manifest_id"].is_string() && done["target"]["manifest_digest"].is_string());
    assert_eq!(done["authoritative_verdicts"][0]["verdict"], "pass");
    assert!(!done["evidence_refs"].as_array().unwrap().is_empty());
    assert_eq!(done["carried_checks"][0]["producer"], "ci-runner");
    assert_eq!(done["carried_checks"][0]["target"], "pass33-build");
    assert_eq!(done["carried_checks"][0]["sha256"], carried_sha);
    assert!(done["limitations"].as_array().unwrap().iter().any(|l| l["source"] == "submission"));
    assert_returned_blocked_and_not_run(out);
}

fn assert_returned_blocked_and_not_run(out: &Value) {
    let held = &out["buckets"]["passed_but_held"][0];
    assert_eq!(held["task_id"], TASK_HELD);
    assert_eq!(held["accepted_closed"], true);
    assert_eq!(held["recheck_scope"], "closed_accepted");
    let ret = find_ticket(&out["buckets"]["returned_for_implementation"], TASK_RET);
    assert!(ret["target"]["manifest_id"].is_string() && ret["target"]["manifest_digest"].is_string(), "{ret}");
    assert!(!ret["evidence_refs"].as_array().unwrap().is_empty(), "{ret}");
    let rev_blk = find_ticket(&out["buckets"]["blocked"], TASK_REV_BLK);
    assert_eq!(rev_blk["authoritative_verdicts"][0]["verdict"], "blocked");
    let not_run = find_ticket(&out["buckets"]["not_run"], TASK_NOT_RUN);
    assert!(not_run["target"]["manifest_id"].is_string() && not_run["target"]["manifest_digest"].is_string(), "{not_run}");
    assert_eq!(not_run["authoritative_verdicts"][0]["verdict"], "not_run");
    let wait_rev = &out["buckets"]["waiting_for_review"][0];
    assert_eq!(wait_rev["authoritative_verdicts"].as_array().unwrap().len(), 0);
}

fn assert_unblocked_and_followups(out: &Value) {
    let eligible = out["newly_eligible_work"].as_array().unwrap();
    assert!(eligible.iter().any(|x| x["kind"] == "unblocked_dependent" && x["task_id"] == TASK_UNBLK), "{out}");
    assert!(eligible.iter().any(|x| x["kind"] == "released_wait" && x["task_id"] == TASK_A3), "{out}");
    let notices = out["outstanding_notices"].as_array().unwrap();
    assert!(notices.iter().any(|x| x["kind"] == "expected_reply_open"), "{out}");
    assert!(notices.iter().any(|x| x["kind"] == "unnotified_released_wait" && x["waiting_task_id"] == TASK_A3), "{out}");
    let handoffs = out["unresolved_handoffs"].as_array().unwrap();
    assert!(handoffs.iter().any(|h| h["task_id"] == TASK_A2 && h["stale"] == false), "{out}");
}

async fn verify_recheck_delta_and_cursor_fence(
    env: &Pass33Env, mcp_a: &mut Mcp, _mcp_b: &mut Mcp, cursor: &str, prior_ret_mf: &str,
) {
    let rot = env.reenroll_worker_b().await;
    let mut mcp_b2 = env.mcp(&rot);
    let list = env.ok(mcp_a, "triage_list", json!({"project_id": PROJECT, "triage_id": TRIAGE_A})).await;
    let a1 = env.ok(mcp_a, "task_get", json!({"project_id": PROJECT, "task_id": TASK_A1})).await;
    env.ok(mcp_a, "group_membership", json!({
        "project_id": PROJECT, "group_id": TRIAGE_A, "task_id": TASK_A1, "action": "remove",
        "expected_revision": list["groups"][0]["revision"], "expected_task_revision": a1["revision"]
    })).await;
    let (att, tok, _) = env.claim_ticket(mcp_a, PROJECT, TASK_RET, json!([]), json!([])).await;
    let (new_ret_mf, _, _) = env.submit_with_report(mcp_a, PROJECT, TASK_RET, (&att, &tok), "Recheck fix").await;
    send_notice_for_event(env, mcp_a, TASK_A5_DONE, "completion", "evt-a5-done").await;
    let delta = env.ok(mcp_a, "triage_outcome", json!({
        "project_id": PROJECT, "triage_id": TRIAGE_A, "since_cursor": cursor, "changed_only": true
    })).await;
    let compact = env.ok(mcp_a, "triage_outcome", json!({
        "project_id":PROJECT, "triage_id":TRIAGE_A, "since_cursor":cursor,
        "changed_only":true, "projection":"summary_v1"
    })).await;
    super::cl1075::compare_outcome(delta.clone(), compact);
    assert_resubmitted_and_delta(&delta, prior_ret_mf, &new_ret_mf);
    let reset = env.err(&mut mcp_b2, "triage_outcome", json!({
        "project_id": PROJECT, "triage_id": TRIAGE_A, "since_cursor": cursor
    })).await;
    assert_eq!(reset["error"]["code"], "CURSOR_RESET", "{reset}");
}

fn assert_resubmitted_and_delta(delta: &Value, prior_ret_mf: &str, new_ret_mf: &str) {
    let changed = delta["changed_since_cursor"]["changed_task_ids"].as_array().unwrap();
    assert!(changed.iter().any(|v| v == TASK_RET), "{delta}");
    assert!(!changed.iter().any(|v| v == TASK_A5_DONE || v == TASK_HELD), "accepted closed work must stay unchanged: {delta}");
    let ret = find_ticket(&delta["tickets"], TASK_RET);
    assert_eq!(ret["target"]["manifest_id"], new_ret_mf);
    assert_ne!(new_ret_mf, prior_ret_mf);
    assert!(ret["authoritative_verdicts"].as_array().unwrap().is_empty(), "old verdicts must not leak: {ret}");
    let lims = ret["limitations"].as_array().unwrap();
    assert!(!lims.iter().any(|l| l["limitation"] == "Fix edge case"), "old rejection must not leak: {ret}");
    assert!(lims.iter().any(|l| l["source"] == "system"), "unreviewed resubmission must note missing verdict: {ret}");
    assert!(!delta["outstanding_notices"].as_array().unwrap().iter().any(|n| n["kind"] == "unnotified_released_wait"), "{delta}");
    assert!(delta["changed_since_cursor"]["left_group_task_ids"].as_array().unwrap().iter().any(|v| v == TASK_A1), "{delta}");
    assert!(delta["unresolved_handoffs"].as_array().unwrap().iter()
        .any(|h| h["task_id"] == TASK_A2 && h["stale"] == true && h["stale_reason"] == "target_session_generation_changed"), "{delta}");
}

async fn setup_reviewer_blocked_and_not_run(env: &Pass33Env, mcp_a: &mut Mcp, mcp_b: &mut Mcp) {
    let (ba, bt, _) = env.claim_ticket(mcp_a, PROJECT, TASK_REV_BLK, json!([]), json!([])).await;
    let (bmf, brr, _) = env.submit_with_report(mcp_a, PROJECT, TASK_REV_BLK, (&ba, &bt), "Rev blocked sub").await;
    let (rba, rbt) = env.claim_review(mcp_b, PROJECT, TASK_REV_BLK, &brr, &bmf).await;
    let bctx = env.ok(mcp_b, "review_context", json!({
        "project_id": PROJECT, "task_id": TASK_REV_BLK, "review_request_id": brr, "target_manifest_id": bmf, "gate": "review"
    })).await;
    env.ok(mcp_b, "review_record", json!({
        "project_id": PROJECT, "attempt_id": rba, "claim_token": rbt,
        "review_request_id": brr, "target_manifest_id": bmf, "gate": "review",
        "verdict": "blocked", "blocked_on": "reviewer", "reason": "Staging device offline",
        "final_report": "Reviewer blocked on staging device", "direction_cursor": bctx["direction_cursor"]
    })).await;
    let (na, nt, _) = env.claim_ticket(mcp_a, PROJECT, TASK_NOT_RUN, json!([]), json!([])).await;
    let (nmf, nrr, _) = env.submit_with_report(mcp_a, PROJECT, TASK_NOT_RUN, (&na, &nt), "Not run sub").await;
    let (rna, rnt) = env.claim_review(mcp_b, PROJECT, TASK_NOT_RUN, &nrr, &nmf).await;
    let nctx = env.ok(mcp_b, "review_context", json!({
        "project_id": PROJECT, "task_id": TASK_NOT_RUN, "review_request_id": nrr, "target_manifest_id": nmf, "gate": "review"
    })).await;
    env.ok(mcp_b, "review_record", json!({
        "project_id": PROJECT, "attempt_id": rna, "claim_token": rnt,
        "review_request_id": nrr, "target_manifest_id": nmf, "gate": "review",
        "verdict": "not_run", "check": "gpu-soak", "reason": "No GPU runner online",
        "final_report": "Check not run", "direction_cursor": nctx["direction_cursor"]
    })).await;
}

async fn send_notice_for_event(env: &Pass33Env, mcp_a: &mut Mcp, source: &str, event_kind: &str, event_id: &str) {
    let plan = env.ok(mcp_a, "wait_notice_prepare", json!({
        "project_id": PROJECT, "source_task_id": source, "event_kind": event_kind, "event_id": event_id
    })).await["data"].clone();
    env.ok(mcp_a, "wait_notice_send", json!({
        "project_id": PROJECT, "notice_plan_id": plan["notice_plan_id"]
    })).await;
}

fn find_ticket<'a>(arr: &'a Value, task_id: &str) -> &'a Value {
    arr.as_array().unwrap().iter().find(|v| v["task_id"] == task_id).unwrap_or_else(|| panic!("missing {task_id}: {arr}"))
}
