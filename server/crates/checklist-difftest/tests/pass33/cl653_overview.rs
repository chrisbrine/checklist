//! End-to-end PG 19 + MCP tests for CL-653 (triage_overview).

use super::harness::*;

pub(crate) async fn run(env: &Pass33Env, mcp_a: &mut Mcp, mcp_b: &mut Mcp) {
    let mut mcp_alpha_only = env.mcp(&env.worker_alpha_only);
    let tr_rev = setup_plan_and_duplicate_keys(env, mcp_a).await;
    let (att_a1, tok_a1, w_id) = setup_active_signals(env, mcp_a, tr_rev).await;
    let (m_a2, rr_a2, ev_a2, m_a3, rr_a3) = submit_review_members(env, mcp_a).await;
    let snap = verify_overview_paging_and_fields(env, mcp_a).await;
    verify_review_reject_held_pass_and_move_during_review(
        env, mcp_a, mcp_b, (&att_a1, &tok_a1, &w_id, &snap), (&m_a2, &rr_a2, &ev_a2, &m_a3, &rr_a3),
    ).await;
    verify_empty_archived_duplicate_keys_and_permissions(env, mcp_a, mcp_b, &mut mcp_alpha_only, &snap).await;
}

async fn setup_plan_and_duplicate_keys(env: &Pass33Env, mcp_a: &mut Mcp) -> i64 {
    for tid in [TASK_A1, TASK_A2, TASK_A3, TASK_A4_DRAFT, TASK_A5_DONE] {
        env.add_to_triage(mcp_a, PROJECT, TRIAGE_A, tid).await;
    }
    sqlx::query("UPDATE checklist.tickets SET status_id='done' WHERE project_id=$1 AND id=$2")
        .bind(PROJECT).bind(TASK_A5_DONE).execute(&env.fixture.pool).await.unwrap();
    env.add_to_triage(mcp_a, OTHER_PROJECT, TRIAGE_B, TASK_B1).await;

    let plan_view = env.ok(mcp_a, "triage_overview", json!({"project_id": PROJECT, "triage_id": TRIAGE_A})).await;
    assert_eq!((&plan_view["read_only"], &plan_view["grants_authority"], &plan_view["membership_mode"]), (&json!(true), &json!(false), &json!("plan")));
    assert_eq!((&plan_view["plan_membership"]["is_plan"], &plan_view["page"]["members_truncated"]), (&json!(true), &json!(false)));
    assert_eq!((&plan_view["summary"]["total_members"], &plan_view["summary"]["draft"], &plan_view["summary"]["done"], &plan_view["summary"]["ready"]), (&json!(5), &json!(1), &json!(1), &json!(3)));
    plan_view["triage"]["revision"].as_i64().unwrap()
}

async fn setup_active_signals(env: &Pass33Env, mcp_a: &mut Mcp, tr_rev: i64) -> (String, String, String) {
    env.ok(mcp_a, "triage_orchestrate", json!({"project_id": PROJECT, "triage_id": TRIAGE_A, "action": "start", "expected_revision": tr_rev})).await;
    let (att_a1, tok_a1, _) = env.claim_ticket(mcp_a, PROJECT, TASK_A1, json!([]), json!([])).await;
    env.ok(mcp_a, "work_checkpoint", json!({
        "project_id": PROJECT, "attempt_id": att_a1, "claim_token": tok_a1,
        "progress": "Implemented core loop", "next_step": "Add tests", "next_responsible_role": "implementer"
    })).await;
    env.ok(mcp_a, "human_request_create", json!({
        "project_id": PROJECT, "task_id": TASK_A1, "title": "Confirm schema",
        "blocking": true, "questions": [{"id": "q1", "prompt": "Proceed?"}]
    })).await;
    env.ok(mcp_a, "message_send", json!({
        "project_id": PROJECT, "task_id": TASK_A1, "body": "Please confirm target",
        "expects_reply": true, "expected_reply_from": {"kind": "session", "session_id": env.worker_b.issuer_id},
        "recipient": {"kind": "session", "session_id": env.worker_b.issuer_id}
    })).await;
    let w = env.ok(mcp_a, "work_wait_record", json!({
        "project_id": PROJECT, "action": "register", "waiting_task_id": TASK_A1, "target_task_id": TASK_A2,
        "reason": "Waiting on SHARED-2", "responsible_party": {"kind": "role", "role": "coordinator"}, "release_event": "completion"
    })).await["data"].clone();
    (att_a1, tok_a1, w["id"].as_str().unwrap().to_owned())
}

async fn submit_review_members(env: &Pass33Env, mcp_a: &mut Mcp) -> (String, String, serde_json::Value, String, String) {
    let (att_a2, tok_a2, _) = env.claim_ticket(mcp_a, PROJECT, TASK_A2, json!([]), json!([])).await;
    let (m_a2, rr_a2, ev_a2) = env.submit_with_report(mcp_a, PROJECT, TASK_A2, (&att_a2, &tok_a2), "A2 report").await;
    let (att_a3, tok_a3, _) = env.claim_ticket(mcp_a, PROJECT, TASK_A3, json!([]), json!([])).await;
    let (m_a3, rr_a3, _) = env.submit_with_report(mcp_a, PROJECT, TASK_A3, (&att_a3, &tok_a3), "A3 report").await;
    (m_a2, rr_a2, ev_a2, m_a3, rr_a3)
}

async fn verify_overview_paging_and_fields(env: &Pass33Env, mcp_a: &mut Mcp) -> String {
    let p1 = env.ok(mcp_a, "triage_overview", json!({"project_id": PROJECT, "triage_id": TRIAGE_A, "limit": 2})).await;
    assert_eq!((&p1["membership_mode"], &p1["active_work"]["count"], &p1["summary"]["in_review"], &p1["page"]["has_more"]), (&json!("orchestrated"), &json!(1), &json!(2), &json!(true)));
    assert_eq!(p1["members"].as_array().unwrap().len(), 2);
    let m1 = &p1["members"][0];
    assert_eq!((&m1["task_id"], &m1["holder"]["session_id"], &m1["last_meaningful_progress"]["progress"]), (&json!(TASK_A1), &json!(env.worker_a.issuer_id), &json!("Implemented core loop")));
    assert_eq!((&m1["owner_dependency"]["pending_blocking_requests"], &m1["outstanding_reply"]["count"], &m1["next_responsible_role"]), (&json!(1), &json!(1), &json!("owner")));
    let m2 = &p1["members"][1];
    assert_eq!((&m2["task_id"], &m2["review_gate"]["state"], &m2["next_responsible_role"]), (&json!(TASK_A2), &json!("pending_claim"), &json!("reviewer")));

    let p2 = env.ok(mcp_a, "triage_overview", json!({"project_id": PROJECT, "triage_id": TRIAGE_A, "limit": 2, "cursor": p1["page"]["next_cursor"]})).await;
    assert_eq!(p2["members"].as_array().unwrap().len(), 2);
    assert_ne!(p1["members"][0]["task_id"], p2["members"][0]["task_id"]);
    let snapshot = p1["snapshot_cursor"].as_str().unwrap();
    let cursor = &p1["page"]["next_cursor"];
    verify_question_change(env, mcp_a, snapshot, cursor).await;
    verify_incomplete_question_coverage(env, mcp_a).await;
    snapshot.to_owned()
}

async fn verify_incomplete_question_coverage(env: &Pass33Env, mcp: &mut Mcp) {
    sqlx::query("INSERT INTO checklist.messages
        (project_id,id,revision,task_id,author,author_kind,author_session_id,origin,kind,effective_audience,body,details,created_at)
        SELECT $1,'question-'||n,1,$2,$3,'worker',$3,'agent','note','all','Question',$4,clock_timestamp()
        FROM generate_series(1,100) n")
        .bind(PROJECT).bind(TASK_A1).bind(&env.worker_a.issuer_id)
        .bind(json!({"expected_response":{"state":"pending","recipients":[]}}))
        .execute(&env.fixture.pool).await.unwrap();
    let view = env.ok(mcp, "triage_overview", json!({"project_id":PROJECT,"triage_id":TRIAGE_A})).await;
    let coverage = &view["members"][0]["outstanding_reply"];
    assert_eq!(coverage["complete"], false);
    assert_eq!(coverage["continuation"]["arguments"]["task_id"], TASK_A1);
    assert_eq!(coverage["continuation"]["tool"], "history_list");
}

async fn verify_question_change(env: &Pass33Env, mcp: &mut Mcp, snapshot: &str, cursor: &Value) {
    // Only the message changes. The number of questions and ticket revision stay fixed.
    sqlx::query("UPDATE checklist.messages SET details=jsonb_set(details, '{expected_response,state}', to_jsonb('partially_answered'::text)) WHERE project_id=$1 AND task_id=$2 AND details->'expected_response'->>'state'='pending'")
        .bind(PROJECT).bind(TASK_A1).execute(&env.fixture.pool).await.unwrap();
    let reset = env.err(mcp, "triage_overview", json!({
        "project_id":PROJECT,"triage_id":TRIAGE_A,"limit":2,"cursor":cursor
    })).await;
    assert_eq!(reset["error"]["code"], "CURSOR_RESET");
    let delta = env.ok(mcp, "triage_overview", json!({
        "project_id":PROJECT,"triage_id":TRIAGE_A,"since_cursor":snapshot,"changed_only":true
    })).await;
    let item = delta["members"].as_array().unwrap().iter().find(|m| m["task_id"] == TASK_A1).unwrap();
    assert_eq!(item["outstanding_reply"]["items"][0]["state"], "partially_answered");
}

async fn verify_review_reject_held_pass_and_move_during_review(
    env: &Pass33Env, mcp_a: &mut Mcp, mcp_b: &mut Mcp,
    (_att_a1, _tok_a1, w_id, snap): (&str, &str, &str, &str),
    (m_a2, rr_a2, ev_a2, m_a3, rr_a3): (&str, &str, &serde_json::Value, &str, &str),
) {
    reject_task_a2_and_update_wait(env, mcp_a, mcp_b, (w_id, snap, m_a2, rr_a2, ev_a2)).await;
    move_task_a3_during_review_and_hold_pass(env, mcp_a, mcp_b, (snap, m_a3, rr_a3)).await;
}

async fn reject_task_a2_and_update_wait(
    env: &Pass33Env, mcp_a: &mut Mcp, mcp_b: &mut Mcp, (w_id, snap, m_a2, rr_a2, ev_a2): (&str, &str, &str, &str, &serde_json::Value),
) {
    let a2_rev = env.ok(mcp_b, "task_get", json!({"project_id": PROJECT, "task_id": TASK_A2})).await["revision"].as_i64().unwrap();
    let rev_claim = env.ok(mcp_b, "work_claim", json!({
        "project_id": PROJECT, "task_id": TASK_A2, "phase": "review",
        "expected_revision": a2_rev, "review_request_id": rr_a2, "target_manifest_id": m_a2, "gate": "review"
    })).await["data"].clone();
    let in_rev_delta = env.ok(mcp_a, "triage_overview", json!({"project_id": PROJECT, "triage_id": TRIAGE_A, "since_cursor": snap, "changed_only": true})).await;
    assert!(in_rev_delta["members"].as_array().unwrap().iter().any(|m| m["task_id"] == TASK_A2 && m["review_gate"]["state"] == "in_review"));

    let rctx = env.ok(mcp_b, "review_context", json!({
        "project_id": PROJECT, "task_id": TASK_A2, "review_request_id": rr_a2, "target_manifest_id": m_a2, "gate": "review"
    })).await;
    env.ok(mcp_b, "review_record", json!({
        "project_id": PROJECT, "attempt_id": rev_claim["id"], "claim_token": rev_claim["claim_token"],
        "review_request_id": rr_a2, "target_manifest_id": m_a2, "gate": "review", "verdict": "reject",
        "final_report": "Needs fix", "direction_cursor": rctx["direction_cursor"],
        "findings": [{"client_ref": "f1", "severity": "blocking", "description": "Missing guard", "evidence_refs": [ev_a2]}]
    })).await;
    env.ok(mcp_a, "work_wait_record", json!({
        "project_id": PROJECT, "action": "update", "wait_id": w_id, "expected_revision": 1, "reason": "Updated wait reason"
    })).await;
}

async fn move_task_a3_during_review_and_hold_pass(
    env: &Pass33Env, mcp_a: &mut Mcp, mcp_b: &mut Mcp, (snap, m_a3, rr_a3): (&str, &str, &str),
) {
    let tr2_rev = env.ok(mcp_b, "triage_list", json!({"project_id": PROJECT, "triage_id": TRIAGE_A_SECOND})).await["groups"][0]["revision"].as_i64().unwrap();
    env.ok(mcp_b, "triage_orchestrate", json!({"project_id": PROJECT, "triage_id": TRIAGE_A_SECOND, "action": "start", "expected_revision": tr2_rev})).await;
    let a3_rev = env.ok(mcp_b, "task_get", json!({"project_id": PROJECT, "task_id": TASK_A3})).await["revision"].as_i64().unwrap();
    let rev_claim3 = env.ok(mcp_b, "work_claim", json!({
        "project_id": PROJECT, "task_id": TASK_A3, "phase": "review",
        "expected_revision": a3_rev, "review_request_id": rr_a3, "target_manifest_id": m_a3, "gate": "review"
    })).await["data"].clone();

    let delta = env.ok(mcp_a, "triage_overview", json!({"project_id": PROJECT, "triage_id": TRIAGE_A, "since_cursor": snap, "changed_only": true})).await;
    let changed_ids: Vec<&str> = delta["members"].as_array().unwrap().iter().filter_map(|m| m["task_id"].as_str()).collect();
    assert_eq!(
        (&delta["summary"]["returned"], &delta["changed_since_cursor"]["exited_task_ids"], &delta["changed_since_cursor"]["moved_members"][0]["current_triage_id"], changed_ids.contains(&TASK_A1), changed_ids.contains(&TASK_A2)),
        (&json!(1), &json!([TASK_A3]), &json!(TRIAGE_A_SECOND), true, true)
    );
    record_held_pass_on_a3(env, mcp_b, (&rev_claim3["id"], &rev_claim3["claim_token"], m_a3, rr_a3)).await;
}

async fn record_held_pass_on_a3(
    env: &Pass33Env, mcp_b: &mut Mcp, (claim_id, claim_tok, m_a3, rr_a3): (&serde_json::Value, &serde_json::Value, &str, &str),
) {
    env.record_pass_verdict(
        mcp_b, PROJECT, (TASK_A3, rr_a3, m_a3),
        (claim_id.as_str().unwrap(), claim_tok.as_str().unwrap(), &env.worker_b.issuer_id),
        Some("pass33-release"),
    ).await;
    let second_ov = env.ok(mcp_b, "triage_overview", json!({"project_id": PROJECT, "triage_id": TRIAGE_A_SECOND})).await;
    assert_eq!((&second_ov["summary"]["accepted"], &second_ov["members"][0]["accepted_gate_state"]), (&json!(1), &json!("passed_held")));
}

async fn verify_empty_archived_duplicate_keys_and_permissions(
    env: &Pass33Env, mcp_a: &mut Mcp, mcp_b: &mut Mcp, mcp_alpha_only: &mut Mcp, snap: &str,
) {
    let empty_n = env.ok(mcp_a, "triage_overview", json!({"project_id": PROJECT, "triage_id": TRIAGE_EMPTY})).await["summary"]["total_members"].clone();
    let arch_mode = env.ok(mcp_a, "triage_overview", json!({"project_id": PROJECT, "triage_id": TRIAGE_ARCHIVED})).await["membership_mode"].clone();
    let beta = env.ok(mcp_b, "triage_overview", json!({"project_id": OTHER_PROJECT, "triage_id": "SHARED-T1"})).await;
    assert_eq!((empty_n, arch_mode, &beta["project_id"], &beta["members"][0]["task_id"]), (json!(0), json!("archived"), &json!(OTHER_PROJECT), &json!(TASK_B1)));
    verify_cursor_reset_and_project_denial(env, mcp_a, mcp_alpha_only, snap).await;
}

async fn verify_cursor_reset_and_project_denial(
    env: &Pass33Env, mcp_a: &mut Mcp, mcp_alpha_only: &mut Mcp, snap: &str,
) {
    let cross_cur = env.err(mcp_a, "triage_overview", json!({"project_id": OTHER_PROJECT, "triage_id": TRIAGE_B, "since_cursor": snap})).await;
    let bad_cur = env.err(mcp_a, "triage_overview", json!({"project_id": PROJECT, "triage_id": TRIAGE_A, "since_cursor": "tampered-token"})).await;
    let alpha_ok = env.ok(mcp_alpha_only, "triage_overview", json!({"project_id": PROJECT, "triage_id": "SHARED-T1"})).await;
    let beta_denied = env.err(mcp_alpha_only, "triage_overview", json!({"project_id": OTHER_PROJECT, "triage_id": "SHARED-T1"})).await;
    let denied_ok = matches!(beta_denied["error"]["code"].as_str(), Some("UNAUTHORIZED" | "FORBIDDEN" | "NOT_FOUND"));
    assert_eq!((&cross_cur["error"]["code"], &bad_cur["error"]["code"], &alpha_ok["project_id"], denied_ok), (&json!("CURSOR_RESET"), &json!("CURSOR_RESET"), &json!(PROJECT), true));
}
