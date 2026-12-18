//! PG 19 integration tests for CL-655 (`triage_parallel_suggest`).

use super::harness::{
    Mcp, PROJECT, Pass33Env, TASK_A1, TASK_A2, TASK_A3, TASK_A4_DRAFT, TASK_A5_DONE, TRIAGE_A,
    Value, json,
};

const TASK_FREE: &str = "p33-655-free";
const TASK_ORDER: &str = "p33-655-order";
const TASK_REV: &str = "p33-655-rev";
const TASK_REJ: &str = "p33-655-rej";

pub(crate) async fn run(env: &Pass33Env, mcp_a: &mut Mcp, mcp_b: &mut Mcp) {
    setup_triage_scenario(env, mcp_a, mcp_b).await;
    let scopes = json!([
        {"task_id": TASK_A1, "file_scopes": [{"path": "src/shared.rs", "access": "write"}]},
        {"task_id": TASK_A3, "file_scopes": [{"path": "src/shared.rs", "access": "write"}]},
        {"task_id": TASK_FREE, "file_scopes": [{"path": "src/isolated.rs", "access": "write"}]}
    ]);
    verify_blocked_reviewer_and_waves(env, mcp_a, &scopes).await;
    verify_independent_reviewer_and_freshness(env, mcp_a, &scopes).await;
    verify_inflight_and_foreign_reviewer(env, mcp_a, mcp_b, &scopes).await;
}

async fn setup_triage_scenario(env: &Pass33Env, mcp_a: &mut Mcp, mcp_b: &mut Mcp) {
    env.ok(mcp_a, "triage_orchestrate", json!({
        "project_id": PROJECT, "action": "start", "triage_id": TRIAGE_A, "expected_revision": 1
    })).await;
    apply_max_parallel_policy(env, mcp_a).await;
    for (id, key, title) in [
        (TASK_FREE, "SHARED-30", "Free Unrelated Task"),
        (TASK_ORDER, "SHARED-31", "Ordering Preference Task"),
        (TASK_REV, "SHARED-32", "Awaiting Independent Review"),
        (TASK_REJ, "SHARED-33", "Rejected Sibling Task"),
    ] {
        env.seed_ready_ticket(PROJECT, id, key, title, json!(["Verify behavior"])).await;
    }
    for tid in [TASK_A1, TASK_A2, TASK_A3, TASK_A4_DRAFT, TASK_A5_DONE, TASK_FREE, TASK_ORDER, TASK_REV, TASK_REJ] {
        env.add_to_triage(mcp_a, PROJECT, TRIAGE_A, tid).await;
    }
    env.link_prereq(mcp_a, PROJECT, TASK_A2, TASK_A1, true).await;
    env.link_prereq(mcp_a, PROJECT, TASK_ORDER, TASK_FREE, false).await;
    setup_review_and_verdicts(env, mcp_a, mcp_b).await;
}

async fn setup_review_and_verdicts(env: &Pass33Env, mcp_a: &mut Mcp, mcp_b: &mut Mcp) {
    let (a5_att, a5_tok, _) = env.claim_ticket(mcp_a, PROJECT, TASK_A5_DONE, json!([]), json!([])).await;
    let (a5_mf, a5_rr, _) = env.submit_with_report(mcp_a, PROJECT, TASK_A5_DONE, (&a5_att, &a5_tok), "A5 done").await;
    let (r5_att, r5_tok) = env.claim_review(mcp_b, PROJECT, TASK_A5_DONE, &a5_rr, &a5_mf).await;
    env.record_pass_verdict(mcp_b, PROJECT, (TASK_A5_DONE, &a5_rr, &a5_mf), (&r5_att, &r5_tok, &env.worker_b.issuer_id), Some("rs-655")).await;
    let (rej_att, rej_tok, _) = env.claim_ticket(mcp_a, PROJECT, TASK_REJ, json!([]), json!([])).await;
    let (rej_mf, rej_rr, _) = env.submit_with_report(mcp_a, PROJECT, TASK_REJ, (&rej_att, &rej_tok), "Rej sub").await;
    let (rr_att, rr_tok) = env.claim_review(mcp_b, PROJECT, TASK_REJ, &rej_rr, &rej_mf).await;
    env.record_verdict(mcp_b, PROJECT, (TASK_REJ, &rej_rr, &rej_mf), (&rr_att, &rr_tok, &env.worker_b.issuer_id), ("reject", None, Some("Needs fix"))).await;
    let (rev_att, rev_tok, _) = env.claim_ticket(mcp_a, PROJECT, TASK_REV, json!([]), json!([])).await;
    env.submit_with_report(mcp_a, PROJECT, TASK_REV, (&rev_att, &rev_tok), "Rev sub").await;
}

async fn verify_blocked_reviewer_and_waves(env: &Pass33Env, mcp_a: &mut Mcp, scopes: &Value) {
    let out = env.ok(mcp_a, "triage_parallel_suggest", json!({
        "project_id": PROJECT, "triage_id": TRIAGE_A, "proposed_scopes": scopes,
        "candidate_reviewers": [env.worker_a.issuer_id], "max_parallel": 5
    })).await;
    assert_read_only_and_policy(&out);
    assert_categories(&out);
    assert_waves(&out);
}

fn assert_read_only_and_policy(out: &Value) {
    assert_eq!(out["read_only"], true);
    assert_eq!(out["grants_authority"], false);
    assert_eq!(out["claims_created"], 0);
    assert_eq!(out["assignments_changed"], 0);
    assert_eq!(out["sessions_launched"], 0);
    assert_eq!(out["overrides_project_policy"], false);
    assert_eq!(out["concurrency"]["effective_limit"], 2);
    assert_eq!(out["concurrency"]["policy_limit"], 2);
    assert_eq!(out["concurrency"]["clamped_by_policy"], true);
}

fn assert_categories(out: &Value) {
    assert!(has_task(&out["blocked_pickup"], TASK_A2), "{out}");
    assert!(has_task(&out["blocked_pickup"], TASK_A4_DRAFT), "{out}");
    assert!(has_task(&out["ordering_preferences"], TASK_ORDER), "{out}");
    assert!(has_task(&out["missing_scope_information"], TASK_ORDER), "{out}");
    assert!(has_task(&out["blocked_reviewers"], TASK_REV), "{out}");
    let acc = out["accepted_closed"].as_array().unwrap();
    assert!(acc.iter().any(|x| x["task_id"] == TASK_A5_DONE && x["rework_required"] == false), "{out}");
    assert!(!out["conflicts"].as_array().unwrap().is_empty(), "{out}");
}

fn assert_waves(out: &Value) {
    let groups = out["suggested_groups"].as_array().unwrap();
    assert!(groups.len() >= 2, "{out}");
    assert!(groups.iter().all(|g| g["members"].as_array().unwrap().len() <= 2), "{out}");
    for g in groups {
        let ids: Vec<&str> = g["members"].as_array().unwrap().iter().filter_map(|m| m["task_id"].as_str()).collect();
        assert!(!(ids.contains(&TASK_A1) && ids.contains(&TASK_A3)), "conflicting files must not share a wave: {g}");
    }
    let w1: Vec<&str> = groups[0]["members"].as_array().unwrap().iter().filter_map(|m| m["task_id"].as_str()).collect();
    assert!(w1.contains(&TASK_A1) && w1.contains(&TASK_FREE), "A1 and free task should pair in Wave 1: {groups:?}");
    assert_eq!(groups[0]["confirmed_conflict_free"], true);
}

async fn verify_independent_reviewer_and_freshness(env: &Pass33Env, mcp_a: &mut Mcp, scopes: &Value) {
    verify_independent_reviewer(env, mcp_a, scopes).await;
    verify_freshness_and_no_mutation(env, mcp_a).await;
}

async fn verify_independent_reviewer(env: &Pass33Env, mcp_a: &mut Mcp, scopes: &Value) {
    let out = env.ok(mcp_a, "triage_parallel_suggest", json!({
        "project_id": PROJECT, "triage_id": TRIAGE_A, "proposed_scopes": scopes,
        "candidate_reviewers": [env.worker_a.issuer_id, env.worker_b.issuer_id], "max_parallel": 2
    })).await;
    assert!(out["blocked_reviewers"].as_array().unwrap().is_empty(), "{out}");
    let rev_member = out["suggested_groups"].as_array().unwrap().iter()
        .flat_map(|g| g["members"].as_array().unwrap())
        .find(|m| m["task_id"] == TASK_REV)
        .expect("TASK_REV should be eligible for independent reviewer B");
    assert_eq!(rev_member["phase"], "review");
    assert_eq!(rev_member["eligible_reviewers"], json!([env.worker_b.issuer_id]));
}

async fn verify_freshness_and_no_mutation(env: &Pass33Env, mcp_a: &mut Mcp) {
    let stale = env.ok(mcp_a, "triage_parallel_suggest", json!({
        "project_id": PROJECT, "triage_id": TRIAGE_A, "expected_triage_revision": 999
    })).await;
    assert_eq!(stale["stale_inputs"], true);
    assert_eq!(stale["refresh_required"], true);
    assert!(stale["suggested_groups"].as_array().unwrap().is_empty());
    assert!(!stale["stale_fields"].as_array().unwrap().is_empty());
    let a1 = env.ok(mcp_a, "task_get", json!({"project_id": PROJECT, "task_id": TASK_A1})).await;
    assert!(a1["active_attempt_id"].is_null(), "suggest must create zero claims");
}

async fn apply_max_parallel_policy(env: &Pass33Env, mcp_a: &mut Mcp) {
    let cur = env.ok(mcp_a, "policy_get", json!({"project_id": PROJECT})).await;
    let projects = env.ok(mcp_a, "project_list", json!({})).await;
    let rev = projects["projects"].as_array().unwrap().iter()
        .find(|p| p["id"] == PROJECT).unwrap()["revision"].clone();
    let mut bad = cur["policy"].clone();
    bad["max_parallel"] = json!(0);
    let err = env.err(mcp_a, "policy_apply", json!({
        "project_id": PROJECT, "expected_revision": rev,
        "policy": bad, "reason": "Reject zero max_parallel"
    })).await;
    assert_eq!(err["error"]["code"], "INVALID_INPUT", "{err}");
    let mut good = cur["policy"].clone();
    good["max_parallel"] = json!(2);
    env.ok(mcp_a, "policy_apply", json!({
        "project_id": PROJECT, "expected_revision": rev,
        "policy": good, "reason": "Set max_parallel=2 via policy_apply"
    })).await;
}

async fn verify_inflight_and_foreign_reviewer(
    env: &Pass33Env, mcp_a: &mut Mcp, mcp_b: &mut Mcp, scopes: &Value,
) {
    let out = env.ok(mcp_a, "triage_parallel_suggest", json!({
        "project_id": PROJECT, "triage_id": TRIAGE_A, "proposed_scopes": scopes,
        "candidate_reviewers": [env.worker_beta_only.issuer_id, "nonexistent-session-id"]
    })).await;
    let blk = out["blocked_reviewers"].as_array().unwrap().iter()
        .find(|b| b["task_id"] == TASK_REV).expect("TASK_REV blocked for foreign/missing reviewers");
    let reasons = blk["blocked_candidates"].as_array().unwrap();
    assert_eq!(reasons.len(), 2);
    assert_eq!(reasons[0]["reason"], "session_unavailable_or_unauthorized");
    assert_eq!(reasons[1]["reason"], "session_unavailable_or_unauthorized");
    verify_inflight_capacity_clamp(env, mcp_a, mcp_b, scopes).await;
}

async fn verify_inflight_capacity_clamp(
    env: &Pass33Env, mcp_a: &mut Mcp, mcp_b: &mut Mcp, scopes: &Value,
) {
    env.claim_ticket(mcp_a, PROJECT, TASK_A1, json!([]), json!([])).await;
    let one_left = env.ok(mcp_a, "triage_parallel_suggest", json!({
        "project_id": PROJECT, "triage_id": TRIAGE_A, "proposed_scopes": scopes, "max_parallel": 5
    })).await;
    assert_eq!(one_left["concurrency"]["in_flight_active"], 1);
    assert_eq!(one_left["concurrency"]["remaining_policy_capacity"], 1);
    assert_eq!(one_left["concurrency"]["effective_limit"], 1);
    assert_eq!(one_left["suggested_groups"][0]["members"].as_array().unwrap().len(), 1);
    env.claim_ticket(mcp_b, PROJECT, TASK_FREE, json!([]), json!([])).await;
    let full = env.ok(mcp_a, "triage_parallel_suggest", json!({
        "project_id": PROJECT, "triage_id": TRIAGE_A, "proposed_scopes": scopes
    })).await;
    assert_eq!(full["concurrency"]["in_flight_active"], 2);
    assert_eq!(full["concurrency"]["effective_limit"], 0);
    assert!(full["suggested_groups"].as_array().unwrap().is_empty());
    assert!(full["excluded"].as_array().unwrap().iter().any(|e| e["category"] == "concurrency_limit_reached"));
}

fn has_task(arr: &Value, task_id: &str) -> bool {
    arr.as_array().into_iter().flatten().any(|v| v["task_id"] == task_id)
}
