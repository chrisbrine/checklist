//! End-to-end PostgreSQL 19 MCP tests for CL-642 (`changes_list`) and CL-643 (`my_work`).

use super::harness::{EPIC_A, Pass31Env, SEED_TASK_A, TRIAGE_A};
use crate::identity_fixture::{OTHER_PROJECT, PROJECT};
use serde_json::{Value, json};

#[checklist_test_pg::pg_test]
async fn cl_642_changes_list_classification_grouping_paging_cursor_reset_and_isolation() {
    let env = Pass31Env::new().await;
    let mut mcp_a = env.mcp(&env.worker_a);
    let mut mcp_b = env.mcp(&env.worker_b);

    // Baseline cursor before activity.
    let baseline = env
        .ok(&mut mcp_a, "changes_list", json!({"project_id": PROJECT, "task_id": SEED_TASK_A}))
        .await;
    let cursor0 = baseline["next_cursor"].as_str().unwrap().to_owned();
    assert!(!baseline.to_string().contains("\"seq\""), "never expose private seq: {baseline}");

    // Generate two consecutive low-value edits, then an ownership claim, then a resource wait checkpoint, then an owner direction delivery.
    let e1 = env
        .ok(&mut mcp_a, "task_edit", json!({"project_id": PROJECT, "task_id": SEED_TASK_A, "expected_revision": 1, "patch": {"title": "Edited Title 1"}}))
        .await;
    let rev = e1["data"]["revision"].as_i64().unwrap();
    let e2 = env
        .ok(&mut mcp_a, "task_edit", json!({"project_id": PROJECT, "task_id": SEED_TASK_A, "expected_revision": rev, "patch": {"title": "Edited Title 2"}}))
        .await;
    let rev2 = e2["data"]["revision"].as_i64().unwrap();
    let claim = env
        .ok(&mut mcp_a, "work_claim", json!({"project_id": PROJECT, "task_id": SEED_TASK_A, "expected_revision": rev2, "phase": "implementation", "policy_revision": 1}))
        .await;
    let (att, tok) = (claim["data"]["id"].as_str().unwrap(), claim["data"]["claim_token"].as_str().unwrap());
    let _ = env
        .ok(&mut mcp_a, "work_checkpoint", json!({"project_id": PROJECT, "attempt_id": att, "claim_token": tok, "progress": "Blocked on DB slot", "waiting_for_resource": "pg-slot"}))
        .await;
    let cur_pol = env.ok(&mut mcp_b, "policy_get", json!({"project_id": PROJECT})).await;
    let mut next_pol = cur_pol["policy"].clone();
    next_pol.as_object_mut().unwrap().remove("agent_rule_changes");
    next_pol["required_gates"] = json!(["review", "human_approval"]);
    let proj_rev: i64 = sqlx::query_scalar("SELECT revision::bigint FROM checklist.projects WHERE id=$1")
        .bind(PROJECT).fetch_one(&env.fixture.pool).await.unwrap();
    let _ = env
        .ok(&mut mcp_b, "policy_apply", json!({"project_id": PROJECT, "expected_revision": proj_rev, "policy": next_pol, "mode": "checkpoint_active", "reason": "Verify policy_updated feed"}))
        .await;
    let (_, delivery_id) = env
        .insert_owner_direction(PROJECT, SEED_TASK_A, &env.worker_a.issuer_id, 1, "Check edge case before submit")
        .await;

    // Seed a private unrelated conversation message for worker_b so worker_a never sees it.
    seed_private_conversation_event(&env, &env.worker_b.issuer_id).await;

    verify_changes_feed(&env, &mut mcp_a, &mut mcp_b, &cursor0, &delivery_id).await;
}

async fn verify_changes_feed(
    env: &Pass31Env,
    mcp_a: &mut checklist_client::commands::mcp::Mcp,
    mcp_b: &mut checklist_client::commands::mcp::Mcp,
    cursor0: &str,
    delivery_id: &str,
) {
    // 1) Replayable read from cursor0 classifies ownership & blockers and groups consecutive edits.
    let page1 = env
        .ok(mcp_a, "changes_list", json!({"project_id": PROJECT, "task_id": SEED_TASK_A, "cursor": cursor0, "limit": 2}))
        .await;
    assert_eq!(page1["has_more"], true, "{page1}");
    let replay = env
        .ok(mcp_a, "changes_list", json!({"project_id": PROJECT, "task_id": SEED_TASK_A, "cursor": cursor0, "limit": 2}))
        .await;
    assert_eq!(page1["changes"], replay["changes"], "lost reply replay must match");

    // 2) Gap-free second page finishes all changes without leaking seq or private messages.
    let cur1 = page1["next_cursor"].as_str().unwrap();
    let page2 = env
        .ok(mcp_a, "changes_list", json!({"project_id": PROJECT, "task_id": SEED_TASK_A, "cursor": cur1, "limit": 10}))
        .await;
    let mut all: Vec<Value> = page1["changes"].as_array().unwrap().clone();
    all.extend(page2["changes"].as_array().unwrap().clone());
    let serialized = Value::Array(all.clone()).to_string();
    assert!(!serialized.contains("\"seq\""), "never expose seq: {serialized}");
    assert!(!serialized.contains("TOP_SECRET_CONV"), "never leak unrelated conversation");
    assert!(all.iter().any(|c| c["category"] == "edit_group" && c["grouped_count"].as_u64().unwrap_or(0) >= 2), "{all:?}");
    assert!(all.iter().any(|c| c["category"] == "ownership"), "{all:?}");
    assert!(all.iter().any(|c| c["category"] == "blocker"), "{all:?}");
    assert!(all.iter().any(|c| c["category"] == "direction" && c["kind"] == "policy_updated"), "{all:?}");

    // 3) Read never acknowledged deliveries or advanced worker_b's position.
    verify_changes_isolation(env, mcp_a, mcp_b, cur1, delivery_id).await;
}

async fn verify_changes_isolation(
    env: &Pass31Env,
    mcp_a: &mut checklist_client::commands::mcp::Mcp,
    mcp_b: &mut checklist_client::commands::mcp::Mcp,
    cur1: &str,
    delivery_id: &str,
) {
    let acked: Option<String> = sqlx::query_scalar(
        "SELECT acknowledged_at::text FROM checklist.deliveries WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(delivery_id)
    .fetch_one(&env.fixture.pool)
    .await
    .unwrap();
    assert!(acked.is_none(), "changes_list must never acknowledge deliveries");
    let b_view = env
        .ok(mcp_b, "changes_list", json!({"project_id": PROJECT, "task_id": SEED_TASK_A, "start_from": "beginning_of_history"}))
        .await;
    assert!(b_view["count"].as_u64().unwrap_or(0) > 0);

    // 4) Wrong-scope cursor returns CURSOR_RESET with safe recovery refresh.
    let wrong_scope = env
        .err(mcp_a, "changes_list", json!({"scope": "my_work", "cursor": cur1}))
        .await;
    assert_eq!(wrong_scope["error"]["code"], "CURSOR_RESET", "{wrong_scope}");
    assert_eq!(wrong_scope["recovery"]["next_action"]["tool"], "changes_list");
    assert!(wrong_scope["recovery"]["next_action"]["arguments"].get("cursor").is_none());

    // 5) my_work scope works without project_id and returns caller's claimed ticket changes.
    let my_changes = env
        .ok(mcp_a, "changes_list", json!({"scope": "my_work", "start_from": "beginning_of_history"}))
        .await;
    assert_eq!(my_changes["scope"]["mode"], "my_work", "{my_changes}");
    assert!(my_changes["count"].as_u64().unwrap_or(0) >= 1, "{my_changes}");
}

#[checklist_test_pg::pg_test]
async fn cl_643_my_work_prioritization_separation_paging_and_grant_reset() {
    let env = Pass31Env::new().await;
    let mut mcp_a = env.mcp(&env.worker_a);
    let mut mcp_b = env.mcp(&env.worker_b);

    // Orchestrate TRIAGE_A as worker_a, add a coworker ticket, and create extra ready suggestions.
    let _ = env
        .ok(&mut mcp_a, "triage_orchestrate", json!({"project_id": PROJECT, "triage_id": TRIAGE_A, "action": "start", "expected_revision": 1}))
        .await;
    let cowork = env
        .ok(&mut mcp_a, "task_create", json!({"project_id": PROJECT, "title": "Coworker Blocked Task", "brief": "Concrete", "readiness": "ready", "epic_id": EPIC_A, "triage_id": TRIAGE_A}))
        .await;
    let cowork_id = cowork["data"]["id"].as_str().unwrap().to_owned();
    let b_claim = env
        .ok(&mut mcp_b, "work_claim", json!({"project_id": PROJECT, "task_id": cowork_id, "expected_revision": 1, "phase": "implementation", "policy_revision": 1}))
        .await;
    let _ = env
        .ok(&mut mcp_b, "work_checkpoint", json!({"project_id": PROJECT, "attempt_id": b_claim["data"]["id"], "claim_token": b_claim["data"]["claim_token"], "progress": "Waiting on Mac runner", "waiting_for_resource": "mac-runner"}))
        .await;

    // Claim SEED_TASK_A as worker_a, create & answer a human request, and deliver an owner direction + ordinary note.
    let a_claim = env
        .ok(&mut mcp_a, "work_claim", json!({"project_id": PROJECT, "task_id": SEED_TASK_A, "expected_revision": 1, "phase": "implementation", "policy_revision": 1}))
        .await;
    assert_eq!(a_claim["data"]["state"], "active");
    let req = env
        .ok(&mut mcp_a, "human_request_create", json!({"project_id": PROJECT, "task_id": SEED_TASK_A, "title": "Confirm API shape", "blocking": true, "questions": [{"id": "q1", "prompt": "Proceed?", "kind": "free_text", "required": true}]}))
        .await;
    let req_id = req["data"]["id"].as_str().unwrap();
    let _ = env.answer_human_request(PROJECT, req_id, json!({"q1": "Yes, proceed"})).await;
    let (_, dir_delivery) = env
        .insert_owner_direction(PROJECT, SEED_TASK_A, &env.worker_a.issuer_id, 1, "Owner top-priority direction")
        .await;

    // Create 3 ready unclaimed suggestions so limit=2 pages cleanly.
    for i in 1..=3 {
        let _ = env
            .ok(&mut mcp_a, "task_create", json!({"project_id": PROJECT, "title": format!("Suggestion {i}"), "brief": "Ready suggestion", "readiness": "ready", "epic_id": EPIC_A}))
            .await;
    }

    verify_my_work_views(&env, &mut mcp_a, &dir_delivery).await;
}

async fn verify_my_work_views(
    env: &Pass31Env,
    mcp_a: &mut checklist_client::commands::mcp::Mcp,
    dir_delivery: &str,
) {
    let view = env
        .ok(mcp_a, "my_work", json!({"limit": 2, "include_suggestions": true}))
        .await;
    assert_my_work_sections(&view);
    assert_my_work_priority(&view);
    let next_cur = view["eligible_suggestions"]["next_cursor"].as_str().unwrap();
    let page2 = env
        .ok(mcp_a, "my_work", json!({"limit": 2, "cursor": next_cur, "include_suggestions": true}))
        .await;
    assert!(!page2["eligible_suggestions"]["items"].as_array().unwrap().is_empty());
    verify_my_work_scope_and_reset(env, mcp_a, dir_delivery, next_cur).await;
}

fn assert_my_work_sections(view: &Value) {
    assert_eq!(view["scope"]["project_count"], 2, "{view}");
    assert_eq!(view["active_claims"].as_array().unwrap().len(), 1, "{view}");
    assert_eq!(view["active_claims"][0]["claim_state"], "active_claim");
    assert_eq!(view["coordination"].as_array().unwrap().len(), 1, "{view}");
    assert_eq!(view["counts"]["answered_requests"], 1, "{view}");
    assert_eq!(view["counts"]["blocked_coworkers"], 1, "{view}");
    assert_eq!(view["messages"]["needs_attention"].as_array().unwrap().len(), 1, "{view}");
}

fn assert_my_work_priority(view: &Value) {
    let prio = view["attention"].as_array().unwrap();
    assert_eq!(prio[0]["kind"], "owner_direction", "{prio:?}");
    assert_eq!(view["recommended_next_step"]["kind"], "owner_direction", "{view}");
    assert!(prio.iter().any(|p| p["kind"] == "answered_request"), "{prio:?}");
    assert!(prio.iter().any(|p| p["kind"] == "blocked_coworker"), "{prio:?}");
    let sugg = &view["eligible_suggestions"];
    assert_eq!(sugg["items"].as_array().unwrap().len(), 2, "{view}");
    assert_eq!(sugg["items"][0]["claim_state"], "unclaimed_suggestion");
    assert_eq!(sugg["has_more"], true, "{view}");
}

async fn verify_my_work_scope_and_reset(
    env: &Pass31Env,
    mcp_a: &mut checklist_client::commands::mcp::Mcp,
    dir_delivery: &str,
    next_cur: &str,
) {
    // Delivery stays unacknowledged after my_work read.
    let acked: Option<String> = sqlx::query_scalar(
        "SELECT acknowledged_at::text FROM checklist.deliveries WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(dir_delivery)
    .fetch_one(&env.fixture.pool)
    .await
    .unwrap();
    assert!(acked.is_none());

    // Explicit project scope narrows cleanly to OTHER_PROJECT (empty queue when suggestions excluded).
    let scoped = env
        .ok(mcp_a, "my_work", json!({"project_id": OTHER_PROJECT, "include_suggestions": false}))
        .await;
    assert_eq!(scoped["scope"]["explicit_scope"], true, "{scoped}");
    assert_eq!(scoped["scope"]["project_id"], OTHER_PROJECT, "{scoped}");
    assert_eq!(scoped["scope"]["project_count"], 1, "{scoped}");
    assert!(scoped["active_claims"].as_array().unwrap().is_empty());
    assert!(scoped["eligible_suggestions"]["items"].as_array().unwrap().is_empty());

    // Grant generation change invalidates prior my_work cursor with CURSOR_RESET.
    sqlx::query("UPDATE checklist.project_grants SET generation=generation+1 WHERE project_id=$1 AND issuer_id=$2")
        .bind(PROJECT)
        .bind(&env.worker_a.issuer_id)
        .execute(&env.fixture.pool)
        .await
        .unwrap();
    let reset = env
        .err(mcp_a, "my_work", json!({"limit": 2, "cursor": next_cur, "include_suggestions": true}))
        .await;
    assert_eq!(reset["error"]["code"], "CURSOR_RESET", "{reset}");
}

async fn seed_private_conversation_event(env: &Pass31Env, only_session: &str) {
    let conv_id = uuid::Uuid::new_v4().to_string();
    let msg_id = uuid::Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO checklist.conversations(project_id,id,revision,owner_participant,created_at) VALUES($1,$2,1,false,clock_timestamp())")
        .bind(PROJECT).bind(&conv_id).execute(&env.fixture.pool).await.unwrap();
    sqlx::query("INSERT INTO checklist.conversation_participants(project_id,conversation_id,session_id,generation) VALUES($1,$2,$3,1)")
        .bind(PROJECT).bind(&conv_id).bind(only_session).execute(&env.fixture.pool).await.unwrap();
    sqlx::query("INSERT INTO checklist.messages(project_id,id,revision,conversation_id,author,author_session_id,author_kind,origin,kind,effective_audience,body,created_at) VALUES($1,$2,1,$3,$4,$4,'worker','agent','direct_message','holder','TOP_SECRET_CONV',clock_timestamp())")
        .bind(PROJECT).bind(&msg_id).bind(&conv_id).bind(only_session).execute(&env.fixture.pool).await.unwrap();
}
