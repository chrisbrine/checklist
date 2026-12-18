//! End-to-end PG 19 + MCP tests for CL-651 (scoped coordination waits).

use super::harness::*;

pub(crate) async fn run(env: &Pass33Env, mcp_a: &mut Mcp, mcp_b: &mut Mcp) {
    seed_dependency_types_and_orchestration(env, mcp_a).await;
    let (att_a, tok_a, _) = env.claim_ticket(mcp_a, PROJECT, TASK_A1, json!([]), json!([])).await;
    let (att_b2, _, _) = env.claim_ticket(mcp_b, PROJECT, TASK_A2, json!([]), json!([])).await;
    let waits = register_multiple_and_exact_waits(env, mcp_a, &att_a).await;
    verify_wait_security_guards(env, mcp_a).await;
    verify_wait_surfaces_and_incoming(env, mcp_a, mcp_b, (&att_a, &tok_a, &att_b2, &waits)).await;
    verify_handoff_and_exact_session_isolation(env, mcp_a, mcp_b, (&att_a, &tok_a, &waits)).await;
    verify_update_release_withdraw_and_stale_gen(env, mcp_a, mcp_b, &waits).await;
}

struct RegisteredWaits {
    handler_w1: Value,
    handler_w2: Value,
    exact_on_task_w3: Value,
    exact_triage_w4: Value,
}

async fn seed_dependency_types_and_orchestration(env: &Pass33Env, mcp_a: &mut Mcp) {
    sqlx::query("UPDATE checklist.tickets SET status_id='done' WHERE project_id=$1 AND id=$2")
        .bind(PROJECT).bind(TASK_A5_DONE).execute(&env.fixture.pool).await.unwrap();
    for (rev, target, req) in [(1, TASK_A5_DONE, true), (2, TASK_A2, false)] {
        env.ok(mcp_a, "task_link", json!({
            "project_id": PROJECT, "task_id": TASK_A1, "expected_revision": rev,
            "action": "add", "relation": "depends_on", "target_task_id": target, "required": req
        })).await;
    }
    let tr_rev = env.ok(mcp_a, "triage_list", json!({"project_id": PROJECT, "triage_id": TRIAGE_A})).await["groups"][0]["revision"].as_i64().unwrap();
    env.ok(mcp_a, "triage_orchestrate", json!({
        "project_id": PROJECT, "triage_id": TRIAGE_A, "action": "start", "expected_revision": tr_rev
    })).await;
}

async fn register_multiple_and_exact_waits(env: &Pass33Env, mcp_a: &mut Mcp, att_a: &str) -> RegisteredWaits {
    let handler_w1 = env.ok(mcp_a, "work_wait_record", json!({
        "project_id": PROJECT, "action": "register", "waiting_task_id": TASK_A1, "target_task_id": TASK_A2,
        "reason": "Waiting on API schema from SHARED-2", "responsible_party": {"kind": "role", "role": "coordinator"}, "release_event": "completion"
    })).await["data"].clone();
    let handler_w2 = env.ok(mcp_a, "work_wait_record", json!({
        "project_id": PROJECT, "action": "register", "waiting_task_id": TASK_A1, "target_task_id": TASK_A3,
        "reason": "Waiting on second dependency SHARED-3", "responsible_party": {"kind": "role", "role": "implementer"}, "release_event": "decision"
    })).await["data"].clone();
    let exact_on_task_w3 = env.ok(mcp_a, "work_wait_record", json!({
        "project_id": PROJECT, "action": "register", "waiting_task_id": TASK_A1,
        "waiter_session_id": env.worker_a.issuer_id, "target_task_id": TASK_A2,
        "reason": "Worker A exact-session wait on SHARED-2", "responsible_party": {"kind": "role", "role": "coordinator"}, "release_event": "manual"
    })).await["data"].clone();
    let exact_triage_w4 = env.ok(mcp_a, "work_wait_record", json!({
        "project_id": PROJECT, "action": "register", "waiter_session_id": env.worker_b.issuer_id,
        "target_triage_id": TRIAGE_A, "reason": "Waiting on orchestrated Triage summary",
        "responsible_party": {"kind": "session", "session_id": env.worker_a.issuer_id}, "release_event": "manual"
    })).await["data"].clone();

    assert_eq!((&handler_w1["wait_kind"], &handler_w1["waiter"]["kind"], &handler_w1["waiter"]["current_recipient"]["session_id"]), (&json!("coordination_wait"), &json!("ticket_handler"), &json!(env.worker_a.issuer_id)));
    assert_eq!((&handler_w1["grants_authority"], &handler_w1["changes_readiness"], &handler_w1["subscribes_session"]), (&json!(false), &json!(false), &json!(false)));
    assert_eq!((&exact_on_task_w3["waiter"]["kind"], &exact_on_task_w3["waiter"]["follows_current_handler"]), (&json!("session"), &json!(false)));
    // Active ticket keeps its claim with multiple coordination waits attached.
    let task_a1 = env.ok(mcp_a, "task_get", json!({"project_id": PROJECT, "task_id": TASK_A1})).await;
    assert_eq!((&task_a1["active_attempt_id"], &task_a1["readiness"]), (&json!(att_a), &json!("ready")));
    RegisteredWaits { handler_w1, handler_w2, exact_on_task_w3, exact_triage_w4 }
}

async fn verify_wait_security_guards(env: &Pass33Env, mcp_a: &mut Mcp) {
    let dup = env.err(mcp_a, "work_wait_record", json!({
        "project_id": PROJECT, "action": "register", "waiting_task_id": TASK_A1, "target_task_id": TASK_A2,
        "reason": "Duplicate", "responsible_party": {"kind": "role", "role": "coordinator"}, "release_event": "completion"
    })).await;
    assert_eq!(dup["error"]["code"], "DUPLICATE_WAIT");
    let cross = env.err(mcp_a, "work_wait_record", json!({
        "project_id": PROJECT, "action": "register", "waiting_task_id": TASK_A1, "target_task_id": TASK_B1,
        "reason": "Cross project", "responsible_party": {"kind": "role", "role": "coordinator"}, "release_event": "completion"
    })).await;
    assert_eq!(cross["error"]["code"], "NOT_FOUND");
    let bad_sess = env.err(mcp_a, "work_wait_record", json!({
        "project_id": PROJECT, "action": "register", "waiter_session_id": "nonexistent-session", "target_task_id": TASK_A2,
        "reason": "Subscribe stranger", "responsible_party": {"kind": "role", "role": "coordinator"}, "release_event": "completion"
    })).await;
    assert_eq!(bad_sess["error"]["code"], "NOT_FOUND");
}

async fn verify_wait_surfaces_and_incoming(
    env: &Pass33Env, mcp_a: &mut Mcp, mcp_b: &mut Mcp, (att_a, tok_a, _att_b2, waits): (&str, &str, &str, &RegisteredWaits),
) {
    verify_checkpoint_and_context_waits(env, mcp_a, (att_a, tok_a)).await;
    verify_my_work_outgoing_and_incoming(env, mcp_a, mcp_b, waits).await;
}

async fn verify_checkpoint_and_context_waits(env: &Pass33Env, mcp_a: &mut Mcp, (att_a, tok_a): (&str, &str)) {
    let cp = env.ok(mcp_a, "work_checkpoint", json!({
        "project_id": PROJECT, "attempt_id": att_a, "claim_token": tok_a,
        "progress": "Blocked on build slot and SHARED-2/3", "waiting_for_resource": "mac-build"
    })).await["data"].clone();
    assert_eq!((cp["coordination_waits"]["outgoing"].as_array().unwrap().len(), cp["required_dependencies"].as_array().unwrap().len()), (3, 1));
    let ctx_a1 = env.ok(mcp_a, "task_context", json!({"project_id": PROJECT, "task_id": TASK_A1})).await;
    let ctx_a2 = env.ok(mcp_a, "task_context", json!({"project_id": PROJECT, "task_id": TASK_A2})).await;
    assert_eq!((ctx_a1["coordination_waits"]["outgoing"].as_array().unwrap().len(), ctx_a2["coordination_waits"]["incoming"].as_array().unwrap().len()), (3, 2));
}

async fn verify_my_work_outgoing_and_incoming(env: &Pass33Env, mcp_a: &mut Mcp, mcp_b: &mut Mcp, waits: &RegisteredWaits) {
    let mw_a = env.ok(mcp_a, "my_work", json!({"project_id": PROJECT})).await;
    let a_waits = mw_a["waits"].as_array().unwrap();
    let has_res = a_waits.iter().any(|w| w["kind"] == "resource_wait");
    let has_w1 = a_waits.iter().any(|w| w["wait_id"] == waits.handler_w1["id"]);
    let has_w2 = a_waits.iter().any(|w| w["wait_id"] == waits.handler_w2["id"]);
    let has_tr_in = mw_a["coordination_waits"]["incoming"].as_array().unwrap().iter().any(|w| w["id"] == waits.exact_triage_w4["id"]);
    assert_eq!((has_res, has_w1, has_w2, has_tr_in), (true, true, true, true));

    let mw_b = env.ok(mcp_b, "my_work", json!({"project_id": PROJECT})).await;
    let b_out = mw_b["coordination_waits"]["outgoing"].as_array().unwrap().iter().any(|w| w["id"] == waits.exact_triage_w4["id"]);
    let b_in = mw_b["coordination_waits"]["incoming"].as_array().unwrap().iter().any(|w| w["id"] == waits.handler_w1["id"]);
    assert_eq!((b_out, b_in), (true, true));
}

async fn verify_handoff_and_exact_session_isolation(
    env: &Pass33Env, mcp_a: &mut Mcp, mcp_b: &mut Mcp, (att_a, tok_a, waits): (&str, &str, &RegisteredWaits),
) {
    let offer = env.ok(mcp_a, "work_handoff_offer", json!({
        "project_id": PROJECT, "attempt_id": att_a, "claim_token": tok_a,
        "target_session_id": env.worker_b.issuer_id, "summary": "Handing off A1"
    })).await["data"].clone();
    env.ok(mcp_b, "work_handoff_accept", json!({"project_id": PROJECT, "offer_id": offer["id"]})).await;

    let listed = env.ok(mcp_b, "work_wait_list", json!({"project_id": PROJECT, "task_id": TASK_A1})).await;
    let out = listed["outgoing"].as_array().unwrap();
    let w1 = out.iter().find(|w| w["id"] == waits.handler_w1["id"]).unwrap();
    let w3 = out.iter().find(|w| w["id"] == waits.exact_on_task_w3["id"]).unwrap();
    assert_eq!((&w1["waiter"]["current_recipient"]["session_id"], &w1["waiter"]["follows_current_handler"]), (&json!(env.worker_b.issuer_id), &json!(true)));
    assert_eq!((&w3["waiter"]["current_recipient"]["session_id"], &w3["waiter"]["follows_current_handler"]), (&json!(env.worker_a.issuer_id), &json!(false)));
    verify_post_handoff_my_work(env, mcp_a, mcp_b, waits).await;
}

async fn verify_post_handoff_my_work(env: &Pass33Env, mcp_a: &mut Mcp, mcp_b: &mut Mcp, waits: &RegisteredWaits) {
    let mw_b = env.ok(mcp_b, "my_work", json!({"project_id": PROJECT})).await;
    let b_has_w1 = mw_b["coordination_waits"]["outgoing"].as_array().unwrap().iter().any(|w| w["id"] == waits.handler_w1["id"]);
    let b_has_w3 = mw_b["coordination_waits"]["outgoing"].as_array().unwrap().iter().any(|w| w["id"] == waits.exact_on_task_w3["id"]);
    let b_waits_w3 = mw_b["waits"].as_array().unwrap().iter().any(|w| w["wait_id"] == waits.exact_on_task_w3["id"]);
    let mw_a = env.ok(mcp_a, "my_work", json!({"project_id": PROJECT})).await;
    let a_has_w3 = mw_a["coordination_waits"]["outgoing"].as_array().unwrap().iter().any(|w| w["id"] == waits.exact_on_task_w3["id"]);
    assert_eq!((b_has_w1, b_has_w3, b_waits_w3, a_has_w3), (true, false, false, true));
}

async fn verify_update_release_withdraw_and_stale_gen(
    env: &Pass33Env, mcp_a: &mut Mcp, mcp_b: &mut Mcp, waits: &RegisteredWaits,
) {
    let updated = env.ok(mcp_b, "work_wait_record", json!({
        "project_id": PROJECT, "action": "update", "wait_id": waits.handler_w1["id"], "expected_revision": 1,
        "target_task_id": TASK_A3, "reason": "Switched wait to SHARED-3"
    })).await["data"].clone();
    assert_eq!((&updated["revision"], &updated["target"]["task_id"], &updated["release_condition_met"]), (&json!(2), &json!(TASK_A3), &json!(false)));

    sqlx::query("UPDATE checklist.tickets SET status_id='done' WHERE project_id=$1 AND id=$2")
        .bind(PROJECT).bind(TASK_A3).execute(&env.fixture.pool).await.unwrap();
    let ready_list = env.ok(mcp_b, "work_wait_list", json!({"project_id": PROJECT, "task_id": TASK_A1})).await;
    let w1_ready = ready_list["outgoing"].as_array().unwrap().iter().find(|w| w["id"] == waits.handler_w1["id"]).unwrap();
    assert_eq!((&w1_ready["release_condition_met"], &ready_list["counts"]["release_ready"]), (&json!(true), &json!(1)));
    verify_stale_gen_and_close_waits(env, mcp_a, waits).await;
}

async fn verify_stale_gen_and_close_waits(env: &Pass33Env, mcp_a: &mut Mcp, waits: &RegisteredWaits) {
    let worker_b_gen2 = env.reenroll_worker_b().await;
    let mut mcp_b2 = env.mcp(&worker_b_gen2);
    let w4_list = env.ok(&mut mcp_b2, "work_wait_list", json!({"project_id": PROJECT, "waiter_session_id": worker_b_gen2.issuer_id})).await;
    assert_eq!(
        (&w4_list["outgoing"][0]["waiter"]["binding_state"], w4_list["outgoing"][0]["waiter"]["current_recipient"].is_null()),
        (&json!("stale_generation"), true)
    );

    for (id, rev, action) in [
        (&waits.handler_w1["id"], 2, "release"),
        (&waits.handler_w2["id"], 1, "withdraw"),
        (&waits.exact_on_task_w3["id"], 1, "withdraw"),
        (&waits.exact_triage_w4["id"], 1, "withdraw"),
    ] {
        let mut args = json!({"project_id": PROJECT, "action": action, "wait_id": id, "expected_revision": rev, "reason": "Cleanup"});
        if action == "release" { args["released_by_event"] = json!("completion"); }
        let out = env.ok(mcp_a, "work_wait_record", args).await["data"].clone();
        assert_eq!(out["state"], if action == "release" { "released" } else { "withdrawn" });
    }
    let active_after = env.ok(&mut mcp_b2, "work_wait_list", json!({"project_id": PROJECT, "task_id": TASK_A1})).await;
    let closed_after = env.ok(&mut mcp_b2, "work_wait_list", json!({"project_id": PROJECT, "task_id": TASK_A1, "include_closed": true})).await;
    assert_eq!((&active_after["counts"]["outgoing"], &closed_after["counts"]["outgoing"]), (&json!(0), &json!(3)));
}
