//! End-to-end PG 19 + MCP tests for CL-656 (work_handoff_prepare and revalidated transfers).

use super::harness::*;

pub(crate) async fn run(env: &Pass33Env, mcp_a: &mut Mcp, mcp_b: &mut Mcp) {
    let (att_a, tok_a, rev_a) = setup_rich_ticket_facts(env, mcp_a, mcp_b).await;
    let (prep, edited) = verify_facts_missing_privacy_and_utf8(env, mcp_a, &tok_a).await;
    verify_revalidation_guards(env, mcp_a, (&att_a, &tok_a, rev_a)).await;
    let worker_b_gen2 = verify_stale_offer_and_withdraw_lifecycle(env, mcp_a, (&att_a, &tok_a, rev_a, &prep, &edited)).await;
    verify_accept_takeover_and_triage_separation(env, mcp_a, &worker_b_gen2, (&att_a, &tok_a)).await;
}

async fn setup_rich_ticket_facts(env: &Pass33Env, mcp_a: &mut Mcp, mcp_b: &mut Mcp) -> (String, String, i64) {
    seed_decision_and_open_finding(env, mcp_a, mcp_b).await;
    let (att_a, tok_a, rev_a) = env.claim_ticket(mcp_a, PROJECT, TASK_A1, json!([]), json!([{"lane_id": "test", "units": 1}])).await;
    env.insert_file_reservation(PROJECT, &att_a, 10, ("write", "fixture-namespace", "/src/handoff.rs")).await;
    env.ok(mcp_a, "work_checkpoint", json!({
        "project_id": PROJECT, "attempt_id": att_a, "claim_token": tok_a,
        "progress": "Completed parsing", "next_step": "Wire endpoint",
        "remaining_steps": ["Wire endpoint", "Run PG tests"], "next_responsible_role": "implementer"
    })).await;
    env.ok(mcp_a, "work_wait_record", json!({
        "project_id": PROJECT, "action": "register", "waiting_task_id": TASK_A2, "target_task_id": TASK_A1,
        "reason": "Needs handoff module", "responsible_party": {"kind": "role", "role": "coordinator"}, "release_event": "completion"
    })).await;
    env.ok(mcp_a, "message_send", json!({
        "project_id": PROJECT, "task_id": TASK_A1, "body": "Please confirm rollout order",
        "expects_reply": true, "expected_reply_from": {"kind": "session", "session_id": env.worker_b.issuer_id},
        "recipient": {"kind": "session", "session_id": env.worker_b.issuer_id}
    })).await;
    (att_a, tok_a, rev_a)
}

async fn seed_decision_and_open_finding(env: &Pass33Env, mcp_a: &mut Mcp, mcp_b: &mut Mcp) {
    sqlx::query("UPDATE checklist.projects SET details = jsonb_set(details, '{pinned_decisions}', '[{\"id\":\"dec-1\",\"title\":\"Use strict SQL plans\",\"body\":\"All queries indexed\"}]'::jsonb, true) WHERE id=$1")
        .bind(PROJECT).execute(&env.fixture.pool).await.unwrap();
    env.add_to_triage(mcp_a, PROJECT, TRIAGE_A, TASK_A1).await;
    let tr_rev = env.ok(mcp_a, "triage_list", json!({"project_id": PROJECT, "triage_id": TRIAGE_A})).await["groups"][0]["revision"].as_i64().unwrap();
    env.ok(mcp_a, "triage_orchestrate", json!({"project_id": PROJECT, "triage_id": TRIAGE_A, "action": "start", "expected_revision": tr_rev})).await;

    let (att0, tok0, _) = env.claim_ticket(mcp_a, PROJECT, TASK_A1, json!([]), json!([])).await;
    let (manifest_id, rr_id, ev_ref) = env.submit_with_report(mcp_a, PROJECT, TASK_A1, (&att0, &tok0), "Initial report").await;
    let rev_in_rev = env.ok(mcp_b, "task_get", json!({"project_id": PROJECT, "task_id": TASK_A1})).await["revision"].as_i64().unwrap();
    let rclaim = env.ok(mcp_b, "work_claim", json!({
        "project_id": PROJECT, "task_id": TASK_A1, "phase": "review",
        "expected_revision": rev_in_rev, "review_request_id": rr_id, "target_manifest_id": manifest_id, "gate": "review"
    })).await["data"].clone();
    let rctx = env.ok(mcp_b, "review_context", json!({
        "project_id": PROJECT, "task_id": TASK_A1, "review_request_id": rr_id, "target_manifest_id": manifest_id, "gate": "review"
    })).await;
    env.ok(mcp_b, "review_record", json!({
        "project_id": PROJECT, "attempt_id": rclaim["id"], "claim_token": rclaim["claim_token"],
        "review_request_id": rr_id, "target_manifest_id": manifest_id, "gate": "review", "verdict": "reject",
        "final_report": "Fix edge case", "direction_cursor": rctx["direction_cursor"],
        "findings": [{"client_ref": "f-desc", "severity": "blocking", "description": "Must check UTF-8 boundary", "evidence_refs": [ev_ref]}]
    })).await;
}

async fn verify_facts_missing_privacy_and_utf8(env: &Pass33Env, mcp_a: &mut Mcp, tok_a: &str) -> (Value, Value) {
    let prep = env.ok(mcp_a, "work_handoff_prepare", json!({"project_id": PROJECT, "task_id": TASK_A1, "target_session_id": env.worker_b.issuer_id})).await;
    assert_rich_facts_and_boundaries(&prep, tok_a);
    let edited = verify_missing_privacy_and_overrides(env, mcp_a).await;
    (prep, edited)
}

fn assert_rich_facts_and_boundaries(prep: &Value, tok_a: &str) {
    assert_eq!(
        (&prep["preview_only"], &prep["transfer_scope"], &prep["facts"]["completed_work"], &prep["facts"]["remaining_steps"]),
        (&json!(true), &json!("ticket_authority"), &json!("Completed parsing"), &json!(["Wire endpoint", "Run PG tests"]))
    );
    assert_eq!(
        (&prep["facts"]["decisions"]["pinned_decisions"][0]["id"], &prep["facts"]["unresolved_findings"][0]["summary"], &prep["facts"]["held_paths"]["file_scopes"][0]["path"]),
        (&json!("dec-1"), &json!("Must check UTF-8 boundary"), &json!("/src/handoff.rs"))
    );
    assert_eq!(
        (
            !prep["facts"]["artifact_references"].as_array().unwrap().is_empty(),
            !prep["facts"]["unanswered_messages"]["messages"].as_array().unwrap().is_empty(),
            prep["facts"]["waiting_tickets"]["coordination_waits"]["incoming"].as_array().unwrap().len(),
            &prep["recommended_action"]["requires_holder_credential"],
            !prep.to_string().contains(tok_a),
        ),
        (true, true, 1, &json!(true), true)
    );
    assert_eq!(
        (&prep["authority_boundaries"]["transfers_ticket_claim"], &prep["authority_boundaries"]["transfers_triage_orchestration"], &prep["authority_boundaries"]["copies_holder_token"], &prep["authority_boundaries"]["infers_process_shutdown"], &prep["authority_boundaries"]["transfers_approval"]),
        (&json!(true), &json!(false), &json!(false), &json!(false), &json!(false))
    );
}

async fn verify_missing_privacy_and_overrides(env: &Pass33Env, mcp_a: &mut Mcp) -> Value {
    let missing_prep = env.ok(mcp_a, "work_handoff_prepare", json!({"project_id": PROJECT, "task_id": TASK_A2})).await;
    let missing: Vec<&str> = missing_prep["missing_information"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert_eq!(
        (missing.contains(&"no_active_claim"), missing.contains(&"no_checkpoint_recorded"), missing.contains(&"no_artifact_references"), missing.contains(&"target_session_not_selected")),
        (true, true, true, true)
    );
    let foreign = env.err(mcp_a, "work_handoff_prepare", json!({"project_id": PROJECT, "task_id": TASK_A1, "target_session_id": env.worker_beta_only.issuer_id})).await;
    let edited = env.ok(mcp_a, "work_handoff_prepare", json!({
        "project_id": PROJECT, "task_id": TASK_A1, "target_session_id": env.worker_b.issuer_id,
        "summary_overrides": {"summary": "Edited summary — 東京 ✅", "remaining_steps": ["Finish tests"]}
    })).await;
    let secret_err = env.err(mcp_a, "work_handoff_prepare", json!({"project_id": PROJECT, "task_id": TASK_A1, "summary_overrides": {"summary": "Use Authorization: Bearer secret-token-123456"}})).await;
    assert_eq!((&foreign["error"]["code"], &edited["edited"], &edited["draft_summary"], &secret_err["error"]["code"]), (&json!("NOT_FOUND"), &json!(true), &json!("Edited summary — 東京 ✅"), &json!("INVALID_INPUT")));
    edited
}

async fn verify_revalidation_guards(env: &Pass33Env, mcp_a: &mut Mcp, (att_a, tok_a, rev_a): (&str, &str, i64)) {
    assert_eq!(env.err(mcp_a, "work_handoff_offer", json!({"project_id": PROJECT, "attempt_id": att_a, "claim_token": tok_a, "expected_revision": rev_a + 10, "target_session_id": env.worker_b.issuer_id, "summary": "Stale"})).await["error"]["code"], "REVISION_CONFLICT");
    assert_eq!(env.err(mcp_a, "work_handoff_offer", json!({"project_id": PROJECT, "attempt_id": att_a, "claim_token": tok_a, "expected_attempt_revision": 1, "target_session_id": env.worker_b.issuer_id, "summary": "Stale attempt"})).await["error"]["code"], "REVISION_CONFLICT");
    assert_eq!(env.err(mcp_a, "work_handoff_offer", json!({"project_id": PROJECT, "attempt_id": att_a, "claim_token": tok_a, "expected_target_generation": 99, "target_session_id": env.worker_b.issuer_id, "summary": "Stale gen"})).await["error"]["code"], "TARGET_CHANGED");
    assert_eq!(env.err(mcp_a, "work_handoff_offer", json!({"project_id": PROJECT, "attempt_id": att_a, "claim_token": tok_a, "target_session_id": env.worker_b.issuer_id, "summary": format!("token is {tok_a}")})).await["error"]["code"], "INVALID_INPUT");
}

async fn verify_stale_offer_and_withdraw_lifecycle(
    env: &Pass33Env, mcp_a: &mut Mcp, (att_a, tok_a, rev_a, prep, edited): (&str, &str, i64, &Value, &Value),
) -> checklist_store_identity::Credentials {
    let offer1 = env.ok(mcp_a, "work_handoff_offer", json!({
        "project_id": PROJECT, "attempt_id": att_a, "claim_token": tok_a, "expected_revision": rev_a,
        "expected_attempt_revision": prep["revalidation"]["expected_attempt_revision"],
        "expected_target_generation": prep["revalidation"]["expected_target_generation"],
        "target_session_id": env.worker_b.issuer_id, "summary": edited["draft_summary"], "handoff_details": {"edited": true}
    })).await["data"].clone();
    let p_offered = env.ok(mcp_a, "work_handoff_prepare", json!({"project_id": PROJECT, "task_id": TASK_A1})).await;
    assert_eq!((&offer1["transfer_kind"], &p_offered["lifecycle_states"]["current_transfer_state"]), (&json!("proposed_transfer"), &json!("proposed_transfer")));

    let worker_b_gen2 = env.reenroll_worker_b().await;
    verify_stale_detection_and_withdraw(env, mcp_a, &worker_b_gen2, &offer1["id"]).await;
    worker_b_gen2
}

async fn verify_stale_detection_and_withdraw(
    env: &Pass33Env, mcp_a: &mut Mcp, worker_b_gen2: &checklist_store_identity::Credentials, offer_id: &Value,
) {
    let mut mcp_b2 = env.mcp(worker_b_gen2);
    let p_stale = env.ok(mcp_a, "work_handoff_prepare", json!({"project_id": PROJECT, "task_id": TASK_A1, "target_session_id": worker_b_gen2.issuer_id})).await;
    let stale_err = env.err(&mut mcp_b2, "work_handoff_accept", json!({"project_id": PROJECT, "offer_id": offer_id})).await;
    let withdrawn = env.ok(mcp_a, "work_handoff", json!({"project_id": PROJECT, "action": "withdraw", "offer_id": offer_id, "expected_revision": 1, "reason": "Target restarted"})).await["data"].clone();
    let p_withdrawn = env.ok(mcp_a, "work_handoff_prepare", json!({"project_id": PROJECT, "task_id": TASK_A1})).await;
    assert_eq!(
        (&p_stale["lifecycle_states"]["stale_offers"][0]["offer_id"], &p_stale["lifecycle_states"]["stale_offers"][0]["stale_reason"], &stale_err["error"]["code"], &withdrawn["transfer_kind"], &p_withdrawn["lifecycle_states"]["current_transfer_state"]),
        (offer_id, &json!("target_session_restarted_generation_changed"), &json!("STALE_CLAIM"), &json!("withdrawn_transfer"), &json!("withdrawn_transfer"))
    );
}

async fn verify_accept_takeover_and_triage_separation(
    env: &Pass33Env, mcp_a: &mut Mcp, worker_b_gen2: &checklist_store_identity::Credentials, (att_a, tok_a): (&str, &str),
) {
    let mut mcp_b2 = env.mcp(worker_b_gen2);
    let offer2 = env.ok(mcp_a, "work_handoff_offer", json!({"project_id": PROJECT, "attempt_id": att_a, "claim_token": tok_a, "expected_target_generation": 2, "target_session_id": worker_b_gen2.issuer_id, "summary": "Fresh offer for gen 2"})).await["data"].clone();
    assert_eq!(env.ok(&mut mcp_b2, "work_handoff_accept", json!({"project_id": PROJECT, "offer_id": offer2["id"]})).await["data"]["transfer_kind"], "accepted_transfer");

    // End-to-end separation: Worker B now holds TASK_A1 claim, while Worker A STILL orchestrates TRIAGE_A!
    let p_acc = env.ok(mcp_a, "work_handoff_prepare", json!({"project_id": PROJECT, "task_id": TASK_A1})).await;
    assert_eq!((&p_acc["lifecycle_states"]["current_transfer_state"], &p_acc["current_claim"]["session_id"]), (&json!("accepted_transfer"), &json!(worker_b_gen2.issuer_id)));
    let tr_prep = env.ok(mcp_a, "work_handoff_prepare", json!({"project_id": PROJECT, "triage_id": TRIAGE_A, "target_session_id": worker_b_gen2.issuer_id})).await;
    assert_eq!((&tr_prep["transfer_scope"], &tr_prep["current_orchestration"]["session_id"], &tr_prep["authority_boundaries"]["transfers_ticket_claim"], &tr_prep["authority_boundaries"]["transfers_triage_orchestration"]), (&json!("triage_orchestration"), &json!(env.worker_a.issuer_id), &json!(false), &json!(true)));

    // Takeover AFTER accepted handoff must report current_transfer_state == "takeover" (NOT "accepted_transfer")!
    let rev_after_accept = env.ok(mcp_a, "task_get", json!({"project_id": PROJECT, "task_id": TASK_A1})).await["revision"].as_i64().unwrap();
    assert_eq!(env.ok(mcp_a, "work_takeover", json!({"project_id": PROJECT, "task_id": TASK_A1, "expected_revision": rev_after_accept, "reason": "Reclaiming after accepted handoff"})).await["data"]["transfer_kind"], "takeover");
    let p_tk = env.ok(mcp_a, "work_handoff_prepare", json!({"project_id": PROJECT, "task_id": TASK_A1})).await;
    assert_eq!(p_tk["lifecycle_states"]["current_transfer_state"], "takeover");
}
