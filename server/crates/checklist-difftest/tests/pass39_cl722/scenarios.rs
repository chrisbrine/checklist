//! End-to-end PostgreSQL 19 + live MCP scenarios for linked reply, owner direction,
//! pending policy acknowledgment, missing claim credentials, and returned review (CL-722).

use super::env::{Cl722Env, TASK_A1};
use super::schema::{ToolCatalog, assert_no_secrets, validate_and_execute_my_work};
use crate::suite_pass39_cl722::identity_fixture::PROJECT;
use checklist_client::commands::mcp::Mcp;
use serde_json::{Value, json};

pub(crate) async fn run_linked_reply_and_owner_direction() {
    let env = Cl722Env::new().await;
    let mut mcp_a = env.mcp(&env.worker_a);
    let mut mcp_b = env.mcp(&env.worker_b);
    let cat_a = ToolCatalog::from_tools_list(&env.list_tools(&mut mcp_a).await);
    let cat_b = ToolCatalog::from_tools_list(&env.list_tools(&mut mcp_b).await);

    let claim = env
        .ok(&mut mcp_a, "work_claim", json!({"project_id": PROJECT, "task_id": TASK_A1, "expected_revision": 1, "phase": "implementation", "policy_revision": 1}))
        .await;
    let tok = claim["data"]["claim_token"].as_str().unwrap().to_owned();
    let secrets = [tok.as_str(), env.worker_a.access_token.as_str()];

    verify_linked_reply(&env, &mut mcp_a, &mut mcp_b, (&cat_a, &cat_b), &secrets).await;
    verify_owner_direction(&env, &mut mcp_a, &cat_a, &secrets).await;
}

async fn verify_linked_reply(
    env: &Cl722Env,
    mcp_a: &mut Mcp,
    mcp_b: &mut Mcp,
    (cat_a, cat_b): (&ToolCatalog, &ToolCatalog),
    secrets: &[&str],
) {
    let ask = env
        .ok(mcp_b, "message_send", json!({"project_id": PROJECT, "task_id": TASK_A1, "body": "Please confirm schema design.", "purpose": "question", "expects_reply": true}))
        .await;
    let del_id = ask["data"]["deliveries"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let view_unread = env
        .ok(mcp_a, "my_work", json!({"project_id": PROJECT}))
        .await;
    assert_unread_reply_rec(&view_unread["recommended_next_step"], &del_id);
    assert!(validate_and_execute_my_work(env, mcp_a, cat_a, &view_unread, secrets).await >= 2);
    assert!(
        !env.delivery_acked(&del_id).await,
        "my_work and session_inbox must never ack"
    );
    verify_sender_and_acked_reply(env, mcp_a, mcp_b, (cat_a, cat_b), &del_id, secrets).await;
}

fn assert_unread_reply_rec(rec: &Value, del_id: &str) {
    assert_eq!(
        (
            &rec["kind"],
            &rec["next_read"]["tool"],
            &rec["next_read"]["arguments"],
            &rec["read_route"]["arguments"],
            &rec["next_action"],
        ),
        (
            &json!("expected_reply"),
            &json!("session_inbox"),
            &json!({"project_id": PROJECT, "delivery_id": del_id}),
            &rec["next_read"]["arguments"],
            &rec["next_read"],
        ),
        "{rec}"
    );
    assert_eq!(
        (
            &rec["action_template"]["tool"],
            &rec["action_template"]["callable"],
            &rec["action_template"]["requires_prior_read"],
            &rec["missing_inputs"][0]["field"],
            &rec["missing_inputs"][0]["supplied_by"],
        ),
        (
            &json!("message_send"),
            &json!(false),
            &json!(true),
            &json!("body"),
            &json!("agent"),
        ),
        "{rec}"
    );
}

async fn verify_sender_and_acked_reply(
    env: &Cl722Env,
    mcp_a: &mut Mcp,
    mcp_b: &mut Mcp,
    (cat_a, cat_b): (&ToolCatalog, &ToolCatalog),
    del_id: &str,
    secrets: &[&str],
) {
    let sender_view = env
        .ok(mcp_b, "my_work", json!({"project_id": PROJECT}))
        .await;
    assert_eq!(
        sender_view["outstanding_replies"][0]["next_read"]["tool"],
        "message_delivery_list"
    );
    validate_and_execute_my_work(
        env,
        mcp_b,
        cat_b,
        &sender_view,
        &[env.worker_b.access_token.as_str()],
    )
    .await;

    env.ok(
        mcp_a,
        "message_ack",
        json!({"project_id": PROJECT, "delivery_id": del_id}),
    )
    .await;
    let view_acked = env
        .ok(mcp_a, "my_work", json!({"project_id": PROJECT}))
        .await;
    assert_eq!(
        (
            &view_acked["recommended_next_step"]["next_read"]["tool"],
            &view_acked["recommended_next_step"]["action_template"]["tool"],
        ),
        (&json!("session_inbox"), &json!("message_send"))
    );
    validate_and_execute_my_work(env, mcp_a, cat_a, &view_acked, secrets).await;
}

async fn verify_owner_direction(
    env: &Cl722Env,
    mcp_a: &mut Mcp,
    cat_a: &ToolCatalog,
    secrets: &[&str],
) {
    let (_, dir_del) = env
        .insert_owner_direction(TASK_A1, &env.worker_a.issuer_id, "Keep reads pure.")
        .await;
    let view_dir = env
        .ok(mcp_a, "my_work", json!({"project_id": PROJECT}))
        .await;
    let top = &view_dir["recommended_next_step"];
    assert_eq!(
        (
            &top["kind"],
            &top["next_read"]["tool"],
            &top["next_read"]["arguments"],
            &top["read_route"]["arguments"]["delivery_id"],
            &top["action_template"]["tool"],
            &top["action_template"]["requires_prior_read"],
        ),
        (
            &json!("owner_direction"),
            &json!("session_inbox"),
            &json!({"project_id": PROJECT, "delivery_id": dir_del}),
            &json!(dir_del),
            &json!("message_ack"),
            &json!(true),
        ),
        "{top}"
    );
    validate_and_execute_my_work(env, mcp_a, cat_a, &view_dir, secrets).await;
    let opened = env
        .ok(
            mcp_a,
            "session_inbox",
            top["next_read"]["arguments"].clone(),
        )
        .await;
    assert_eq!(
        (&opened["view"], &opened["item"]["message"]["body"]),
        (&json!("exact"), &json!("Keep reads pure."))
    );
    assert!(!env.delivery_acked(&dir_del).await);
}

pub(crate) async fn run_policy_credentials_and_returned_review() {
    let env = Cl722Env::new().await;
    let mut mcp_a = env.mcp(&env.worker_a);
    let mut mcp_b = env.mcp(&env.worker_b);
    let cat_a = ToolCatalog::from_tools_list(&env.list_tools(&mut mcp_a).await);

    let claim = env
        .ok(&mut mcp_a, "work_claim", json!({"project_id": PROJECT, "task_id": TASK_A1, "expected_revision": 1, "phase": "implementation", "policy_revision": 1}))
        .await;
    let att = claim["data"]["id"].as_str().unwrap().to_owned();
    let tok = claim["data"]["claim_token"].as_str().unwrap().to_owned();
    let secrets = [tok.as_str(), env.worker_a.access_token.as_str()];

    env.ok(&mut mcp_a, "work_checkpoint", json!({"project_id": PROJECT, "attempt_id": att, "claim_token": tok, "progress": "Waiting on slot", "waiting_for_resource": "pg-slot"})).await;
    apply_checkpoint_active_policy(&env, &mut mcp_b).await;
    let ret_task = env.seed_returned_review(&env.worker_a.issuer_id).await;

    let view = env
        .ok(&mut mcp_a, "my_work", json!({"project_id": PROJECT}))
        .await;
    let task_rev = view["active_claims"][0]["task_revision"]
        .as_i64()
        .expect("active claim task_revision");
    assert_policy_wait_and_returned_items(&view, &ret_task);
    assert!(validate_and_execute_my_work(&env, &mut mcp_a, &cat_a, &view, &secrets).await >= 3);
    verify_checkpoint_required(&env, &mut mcp_a, &cat_a, (&att, &tok), &secrets).await;
    verify_stale_and_recovery_claims(&env, &mut mcp_a, &cat_a, (&att, task_rev), &secrets).await;
}

async fn apply_checkpoint_active_policy(env: &Cl722Env, mcp_b: &mut Mcp) {
    let cur = env
        .ok(mcp_b, "policy_get", json!({"project_id": PROJECT}))
        .await;
    let mut pol = cur["policy"].clone();
    pol.as_object_mut().unwrap().remove("agent_rule_changes");
    pol["required_gates"] = json!(["review", "human_approval"]);
    let rev: i64 =
        sqlx::query_scalar("SELECT revision::bigint FROM checklist.projects WHERE id=$1")
            .bind(PROJECT)
            .fetch_one(&env.fixture.pool)
            .await
            .unwrap();
    env.ok(mcp_b, "policy_apply", json!({"project_id": PROJECT, "expected_revision": rev, "policy": pol, "mode": "checkpoint_active", "reason": "CL-722 test"})).await;
}

fn assert_policy_wait_and_returned_items(view: &Value, ret_task: &str) {
    assert_policy_claim_and_wait(&view["active_claims"][0], &view["waits"][0]);
    let ret = view["attention"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["kind"] == "returned_review")
        .unwrap();
    assert_eq!(
        (
            &ret["task_id"],
            &ret["next_read"]["tool"],
            &ret["next_read"]["arguments"]["detail_level"],
            &ret["action_template"]["tool"],
            &ret["missing_inputs"][0]["field"],
        ),
        (
            &json!(ret_task),
            &json!("task_context"),
            &json!("full"),
            &json!("work_claim"),
            &json!("policy_revision"),
        )
    );
}

fn assert_policy_claim_and_wait(claim: &Value, wait: &Value) {
    let miss_fields: Vec<&str> = claim["missing_inputs"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["field"].as_str())
        .collect();
    assert_eq!(
        (
            &claim["next_read"]["tool"],
            &claim["next_action"]["tool"],
            &claim["action_template"]["tool"],
            &claim["action_template"]["callable"],
            miss_fields,
        ),
        (
            &json!("task_context"),
            &json!("task_context"),
            &json!("work_checkpoint"),
            &json!(false),
            vec!["claim_token", "progress"],
        ),
        "{claim}"
    );
    assert_eq!(
        (
            &wait["kind"],
            &wait["next_read"]["tool"],
            &wait["next_action"]["tool"],
            &wait["action_template"]["tool"],
        ),
        (
            &json!("resource_wait"),
            &json!("task_context"),
            &json!("task_context"),
            &json!("work_checkpoint"),
        )
    );
}

async fn verify_checkpoint_required(
    env: &Cl722Env,
    mcp_a: &mut Mcp,
    cat_a: &ToolCatalog,
    (att, tok): (&str, &str),
    secrets: &[&str],
) {
    let cp_req = env.err(mcp_a, "policy_acknowledge", json!({"project_id": PROJECT, "attempt_id": att, "claim_token": tok, "reason": "ack early"})).await;
    assert_no_secrets(&cp_req, secrets);
    let cp_next = &cp_req["recovery"]["next_action"];
    assert_eq!(
        (
            &cp_req["error"]["code"],
            &cp_next["tool"],
            &cp_next["callable"],
            &cp_next["action_template"]["tool"],
        ),
        (
            &json!("CHECKPOINT_REQUIRED"),
            &json!("policy_get"),
            &json!(true),
            &json!("work_checkpoint"),
        ),
        "{cp_req}"
    );
    cat_a.validate_call(cp_next);
    cat_a.validate_template(
        &cp_next["action_template"],
        cp_next["missing_inputs"].as_array().unwrap(),
    );
    env.ok(mcp_a, "policy_get", cp_next["arguments"].clone())
        .await;
}

async fn verify_stale_and_recovery_claims(
    env: &Cl722Env,
    mcp_a: &mut Mcp,
    cat_a: &ToolCatalog,
    (att, task_rev): (&str, i64),
    secrets: &[&str],
) {
    let stale = env.err(mcp_a, "work_checkpoint", json!({"project_id": PROJECT, "attempt_id": att, "claim_token": "0".repeat(64), "progress": "wrong"})).await;
    assert_eq!(stale["error"]["code"], "STALE_CLAIM", "{stale}");
    assert_no_secrets(&stale, secrets);
    let stale_next = &stale["recovery"]["next_action"];
    cat_a.validate_call(stale_next);
    env.ok(
        mcp_a,
        stale_next["tool"].as_str().unwrap(),
        stale_next["arguments"].clone(),
    )
    .await;

    let rec = env
        .err(
            mcp_a,
            "work_claim",
            json!({"project_id": PROJECT, "task_id": TASK_A1, "expected_revision": task_rev}),
        )
        .await;
    assert_no_secrets(&rec, secrets);
    let rec_next = &rec["recovery"]["next_action"];
    assert_eq!(
        (
            &rec["error"]["code"],
            &rec_next["tool"],
            &rec_next["callable"],
            &rec_next["next_read"]["tool"],
        ),
        (
            &json!("CLAIM_RECOVERY_REQUIRED"),
            &json!("work_takeover"),
            &json!(false),
            &json!("work_resume"),
        ),
        "{rec}"
    );
    cat_a.validate_call(&rec_next["next_read"]);
    cat_a.validate_template(
        &rec_next["action_template"],
        rec_next["missing_inputs"].as_array().unwrap(),
    );
    env.ok(
        mcp_a,
        "work_resume",
        rec_next["next_read"]["arguments"].clone(),
    )
    .await;
}
