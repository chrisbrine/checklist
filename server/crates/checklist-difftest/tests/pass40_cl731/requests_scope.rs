//! Live PostgreSQL 19 verification for Symptoms 4, 6, and 7:
//! - Acknowledged but unanswered request (`expects_reply`, `message_ack`, Human Request)
//! - Live schema/catalog enforcement (`service_info` + unknown-arg refusal)
//! - Ambiguous and unregistered `project_resolve` (refusing `workspace_path`/`root_path`/foreign)

use super::harness::{RecoveryEnv, TASK_MSGS};
use crate::suite_pass40_cl731::identity_fixture::PROJECT;
use serde_json::json;

pub(crate) async fn run_acknowledged_unanswered_requests(env: &RecoveryEnv) {
    env.ok(
        &env.worker_a,
        "work_claim",
        json!({"project_id": PROJECT, "task_id": TASK_MSGS, "expected_revision": 1}),
    )
    .await;
    let sent = env
        .ok(
            &env.coordinator,
            "message_send",
            json!({
                "project_id": PROJECT, "task_id": TASK_MSGS,
                "body": "Confirm timeout policy?", "purpose": "question", "expects_reply": true
            }),
        )
        .await["data"]
        .clone();
    let msg_id = sent["id"].as_str().unwrap().to_owned();
    let del_id = sent["deliveries"][0]["id"].as_str().unwrap().to_owned();

    // Ack alone NEVER answers expects_reply.
    env.ok(
        &env.worker_a,
        "message_ack",
        json!({"project_id": PROJECT, "delivery_id": del_id}),
    )
    .await;
    let timeline = env
        .ok(
            &env.coordinator,
            "message_delivery_list",
            json!({"project_id": PROJECT, "message_id": msg_id, "task_id": TASK_MSGS}),
        )
        .await;
    assert_eq!(timeline["deliveries"][0]["explicitly_received"], true);
    let outstanding = env
        .ok(&env.coordinator, "my_work", json!({"project_id": PROJECT}))
        .await["outstanding_replies"]
        .clone();
    assert!(
        outstanding
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["message_id"] == msg_id),
        "message_ack must leave expects_reply outstanding: {outstanding}"
    );

    verify_message_refusals_and_linked_reply(env, &msg_id).await;
    verify_owner_human_request_wait(env).await;
}

async fn verify_message_refusals_and_linked_reply(env: &RecoveryEnv, msg_id: &str) {
    // Refusal 1: reply loop (expects_reply: true on reply) refuses INVALID_INPUT.
    let loop_err = env
        .err(
            &env.worker_a,
            "message_send",
            json!({
                "project_id": PROJECT, "task_id": TASK_MSGS,
                "reply_to": msg_id, "body": "Bounce back", "expects_reply": true
            }),
        )
        .await;
    assert_eq!(loop_err["error"]["code"], "FORBIDDEN", "{loop_err}");

    // Refusal 2: foreign/unknown recipient session_id refuses FORBIDDEN.
    let foreign_err = env
        .err(
            &env.coordinator,
            "message_send",
            json!({
                "project_id": PROJECT, "task_id": TASK_MSGS, "body": "Hello ghost",
                "recipient": {"kind": "session", "session_id": "nonexistent-session"}
            }),
        )
        .await;
    assert_eq!(foreign_err["error"]["code"], "FORBIDDEN", "{foreign_err}");

    // Success: linked reply clears outstanding_replies.
    env.ok(
        &env.worker_a,
        "message_send",
        json!({
            "project_id": PROJECT, "task_id": TASK_MSGS,
            "reply_to": msg_id, "body": "Confirmed: check command_status first."
        }),
    )
    .await;
    let after = env
        .ok(&env.coordinator, "my_work", json!({"project_id": PROJECT}))
        .await["outstanding_replies"]
        .clone();
    assert!(
        !after
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["message_id"] == msg_id),
        "linked reply must clear outstanding_replies: {after}"
    );
}

async fn verify_owner_human_request_wait(env: &RecoveryEnv) {
    let req = env
        .ok(
            &env.worker_a,
            "human_request_create",
            json!({
                "project_id": PROJECT, "task_id": TASK_MSGS,
                "title": "Confirm retention policy",
                "questions": [{
                    "id": "q1", "prompt": "Keep 30 days?",
                    "kind": "single_select", "options": ["Yes", "No"]
                }]
            }),
        )
        .await["data"]
        .clone();
    let req_id = req["id"].as_str().unwrap();
    let ctx = env
        .ok(
            &env.worker_a,
            "task_context",
            json!({"project_id": PROJECT, "task_id": TASK_MSGS}),
        )
        .await;
    assert_eq!(ctx["next_action"], "await_human_answer", "{ctx}");
    let fetched = env
        .ok(
            &env.worker_a,
            "human_request_get",
            json!({"project_id": PROJECT, "request_id": req_id}),
        )
        .await;
    assert_eq!(fetched["id"], req_id, "{fetched}");
    assert_eq!(fetched["state"], "pending", "{fetched}");
    assert!(fetched.get("owner_actions").is_none());
}

pub(crate) async fn run_live_catalog_and_project_resolution(env: &RecoveryEnv) {
    let info = env
        .ok(&env.ambiguous_worker, "service_info", json!({}))
        .await;
    assert!(info["caller"]["session_id"].is_string(), "{info}");
    verify_ambiguous_resolve_and_refusals(env).await;
    verify_explicit_and_unregistered_resolve(env).await;
}

async fn verify_ambiguous_resolve_and_refusals(env: &RecoveryEnv) {
    let ambig = env
        .ok(&env.ambiguous_worker, "project_resolve", json!({}))
        .await;
    assert_eq!(ambig["state"], "ambiguous", "{ambig}");
    assert!(ambig["project_id"].is_null());
    assert_eq!(ambig["candidates"].as_array().unwrap().len(), 2);
    assert_eq!(ambig["duplicate_key_prefixes"], json!(["CL731"]));

    for bad in [
        json!({"workspace_path": "/workspaces/checklist"}),
        json!({"root_path": "/workspaces/checklist"}),
    ] {
        let e = env.err(&env.ambiguous_worker, "project_resolve", bad).await;
        assert_eq!(e["error"]["code"], "INVALID_INPUT", "{e}");
    }
    let foreign = env
        .err(
            &env.ambiguous_worker,
            "project_resolve",
            json!({"project_id": "foreign-project"}),
        )
        .await;
    assert_eq!(foreign["error"]["code"], "FORBIDDEN", "{foreign}");
}

async fn verify_explicit_and_unregistered_resolve(env: &RecoveryEnv) {
    let explicit = env
        .ok(
            &env.ambiguous_worker,
            "project_resolve",
            json!({"project_id": PROJECT}),
        )
        .await;
    assert_eq!(
        (
            &explicit["state"],
            &explicit["selected_by"],
            &explicit["project_id"],
        ),
        (&json!("registered"), &json!("explicit"), &json!(PROJECT))
    );

    let revoked_err = env
        .err(&env.unregistered_worker, "project_resolve", json!({}))
        .await;
    assert_eq!(
        (
            &revoked_err["error"]["code"],
            &revoked_err["recovery"]["next_action"]["tool"],
            &revoked_err["recovery"]["retry"]["intent_policy"],
        ),
        (
            &json!("NOT_AUTHORIZED"),
            &json!("service_info"),
            &json!("do_not_retry"),
        ),
        "{revoked_err}"
    );
    verify_unregistered_pg_resolve(env).await;
}

async fn verify_unregistered_pg_resolve(env: &RecoveryEnv) {
    let mut conn = env.fixture.pool.acquire().await.unwrap();
    let unreg = checklist_store_projects::resolution::resolve(
        &mut conn,
        &env.unregistered_worker.issuer_id,
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        (
            &unreg.value["state"],
            &unreg.value["binding_source"],
            unreg.value["project_id"].is_null(),
            &unreg.value["candidates"],
        ),
        (&json!("unregistered"), &json!("none"), true, &json!([])),
        "{}",
        unreg.value
    );
    assert!(
        checklist_store_projects::resolution::resolve(
            &mut conn,
            &env.unregistered_worker.issuer_id,
            Some(PROJECT),
        )
        .await
        .is_err()
    );
}
