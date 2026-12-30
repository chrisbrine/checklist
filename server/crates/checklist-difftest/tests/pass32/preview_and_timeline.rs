//! CL-648 (recipient & delivery capability preview) and CL-440 (readable delivery timeline).

use super::harness::{Pass32Env, TASK_A1, TASK_A2, TRIAGE_A};
use crate::suite_pass32::identity_fixture::PROJECT;
use checklist_client::commands::mcp::Mcp;
use checklist_domain::communication::container_relay::{Outcome, Reason};
use checklist_store_native::desktop::HostDeliveryResult;
use serde_json::json;
use uuid::Uuid;

#[checklist_test_pg::pg_test]
async fn preview_explains_recipients_dedup_capabilities_and_refuses_stale_route() {
    let env = Pass32Env::new().await;
    let (mut mcp_a, mut mcp_b, mut mcp_c) = env.mcps();

    assert_unclaimed_preview(&env, &mut mcp_a).await;
    let (attempt_c, token_c) = claim_both_roles_on_claude(&env, &mut mcp_c).await;
    let prepared_token = assert_dedup_and_capabilities(&env, &mut mcp_a).await;

    env.ok(
        &mut mcp_c,
        "work_release",
        json!({
            "project_id": PROJECT,
            "attempt_id": attempt_c,
            "claim_token": token_c,
            "reason": "Releasing to trigger recipient drift",
        }),
    )
    .await;
    env.claim_ticket(&mut mcp_b, PROJECT, TASK_A1).await;

    let stale_send = env
        .err(
            &mut mcp_a,
            "message_send",
            json!({
                "project_id": PROJECT,
                "task_id": TASK_A1,
                "body": "Checking deduplicated preview",
                "mention_target": prepared_token,
            }),
        )
        .await;
    assert_eq!(
        stale_send["error"]["code"], "RECIPIENT_CHANGED",
        "{stale_send}"
    );
}

async fn assert_unclaimed_preview(env: &Pass32Env, mcp_a: &mut Mcp) {
    let empty_preview = env
        .ok(
            mcp_a,
            "message_mentions_prepare",
            json!({"project_id": PROJECT, "task_id": TASK_A2, "body": "Anyone holding this?"}),
        )
        .await;
    assert_eq!(empty_preview["data"]["state"], "untagged");
    assert_eq!(empty_preview["data"]["no_current_recipient"], true);
    assert_eq!(
        empty_preview["data"]["expected_delivery_status"],
        "saved_for_pickup"
    );
}

async fn claim_both_roles_on_claude(env: &Pass32Env, mcp_c: &mut Mcp) -> (String, String) {
    env.ok(
        mcp_c,
        "triage_orchestrate",
        json!({"project_id": PROJECT, "triage_id": TRIAGE_A, "action": "start", "expected_revision": 1}),
    )
    .await;
    env.ok(
        mcp_c,
        "group_membership",
        json!({"project_id": PROJECT, "kind": "triage", "group_id": TRIAGE_A, "action": "add", "task_id": TASK_A1, "expected_revision": 2}),
    )
    .await;
    env.claim_ticket(mcp_c, PROJECT, TASK_A1).await
}

async fn assert_dedup_and_capabilities(env: &Pass32Env, mcp_a: &mut Mcp) -> String {
    let preview = env
        .ok(
            mcp_a,
            "message_mentions_prepare",
            json!({"project_id": PROJECT, "task_id": TASK_A1, "body": "Checking deduplicated preview"}),
        )
        .await;
    let data = &preview["data"];
    assert_eq!(data["no_current_recipient"], false);
    assert_eq!(data["expected_delivery_status"], "queued");
    assert_eq!(data["delivery_capability"], "native_notification_possible");
    assert_eq!(data["recipients"].as_array().unwrap().len(), 1);
    let recipient = &data["recipients"][0];
    assert_eq!(recipient["session_id"], env.claude_worker.issuer_id);
    assert_eq!(recipient["deduplicated"], true);
    assert_eq!(
        recipient["delivery_capability"],
        "native_notification_possible"
    );

    let codex_preview = env
        .ok(
            mcp_a,
            "message_mentions_prepare",
            json!({
                "project_id": PROJECT,
                "recipient": {"kind": "session", "session_id": env.worker_b.issuer_id},
                "body": "Direct preview to codex worker",
            }),
        )
        .await;
    assert_eq!(codex_preview["data"]["delivery_capability"], "pickup_only");
    assert_eq!(
        codex_preview["data"]["recipients"][0]["delivery_capability"],
        "pickup_only"
    );
    data["mention_target"].as_str().unwrap().to_owned()
}

#[checklist_test_pg::pg_test]
async fn delivery_timeline_preserves_retries_deduplicates_replays_and_separates_transport_from_ack()
{
    let env = Pass32Env::new().await;
    let mut mcp_a = env.mcp(&env.worker_a);
    let mut mcp_c = env.mcp(&env.claude_worker);

    assert_zero_copy_timeline(&env, &mut mcp_a).await;
    env.claim_ticket(&mut mcp_c, PROJECT, TASK_A1).await;
    let sent = env
        .ok(
            &mut mcp_a,
            "message_send",
            json!({"project_id": PROJECT, "task_id": TASK_A1, "body": "Timeline multi-attempt note"}),
        )
        .await;
    let msg_id = sent["data"]["id"].as_str().unwrap();
    let del_id = sent["data"]["deliveries"][0]["id"].as_str().unwrap();
    record_retry_sequence(&env, del_id).await;
    assert_timeline_before_and_after_ack(&env, &mut mcp_a, &mut mcp_c, msg_id, del_id).await;
}

async fn assert_zero_copy_timeline(env: &Pass32Env, mcp_a: &mut Mcp) {
    let zero = env
        .ok(
            mcp_a,
            "message_send",
            json!({"project_id": PROJECT, "task_id": TASK_A2, "body": "Saved for pickup note"}),
        )
        .await;
    let zero_id = zero["data"]["id"].as_str().unwrap();
    let zero_list = env
        .ok(
            mcp_a,
            "message_delivery_list",
            json!({"project_id": PROJECT, "message_id": zero_id, "task_id": TASK_A2}),
        )
        .await;
    assert_eq!(zero_list["delivery_status"], "saved_for_pickup");
    assert_eq!(zero_list["timeline"][0]["stage"], "saved_for_pickup");
    assert_eq!(zero_list["timeline"][0]["proves_receipt"], false);
}

async fn record_retry_sequence(env: &Pass32Env, del_id: &str) {
    let claude_uuid = Uuid::parse_str(&env.claude_worker.issuer_id).unwrap();
    for outcome in [
        Outcome::Refused {
            reason: Reason::NoHostRoute,
        },
        Outcome::Refused {
            reason: Reason::T3Timeout,
        },
        // Out-of-order replay of an earlier identical refusal must not duplicate or overwrite.
        Outcome::Refused {
            reason: Reason::NoHostRoute,
        },
        Outcome::Relayed,
    ] {
        env.fixture
            .service
            .host_delivery_result(
                &env.claude_machine.access_token,
                del_id,
                HostDeliveryResult::Container {
                    recipient_session_id: claude_uuid,
                    recipient_generation: env
                        .claude_worker
                        .issuer_generation
                        .parse::<i64>()
                        .unwrap(),
                    container_result: outcome,
                },
            )
            .await
            .unwrap();
    }
}

fn assert_before_ack_timeline(del: &serde_json::Value) {
    assert_eq!(del["explicitly_received"], false);
    assert_eq!(del["route_receipt"]["result"], "relayed");
    let receipts = del["route_receipts"].as_array().unwrap();
    assert_eq!(
        receipts.len(),
        3,
        "expected refused(A) + refused(B) + relayed without out-of-order duplicate: {del}"
    );
    assert_eq!(receipts[0]["result"], "refused");
    assert_eq!(receipts[1]["result"], "refused");
    assert_eq!(receipts[2]["result"], "relayed");
    let timeline = del["timeline"].as_array().unwrap();
    assert_eq!(timeline.len(), 4, "queued + 3 distinct receipts: {del}");
    assert!(timeline.iter().all(|e| e["proves_receipt"] == false));
}

async fn assert_timeline_before_and_after_ack(
    env: &Pass32Env,
    mcp_a: &mut Mcp,
    mcp_c: &mut Mcp,
    msg_id: &str,
    del_id: &str,
) {
    let query = json!({"project_id": PROJECT, "message_id": msg_id, "task_id": TASK_A1});
    let before_ack = env.ok(mcp_a, "message_delivery_list", query.clone()).await;
    assert_before_ack_timeline(&before_ack["deliveries"][0]);

    env.ok(
        mcp_c,
        "message_ack",
        json!({"project_id": PROJECT, "delivery_id": del_id}),
    )
    .await;
    let after_ack = env.ok(mcp_c, "message_delivery_list", query).await;
    let del_after = &after_ack["deliveries"][0];
    assert_eq!(del_after["explicitly_received"], true);
    let final_timeline = del_after["timeline"].as_array().unwrap();
    assert_eq!(final_timeline.len(), 5, "queued + 3 receipts + ack: {del_after}");
    assert_eq!(final_timeline[4]["stage"], "acknowledged");
    assert_eq!(final_timeline[4]["proves_receipt"], true);
}
