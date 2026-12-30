//! Acceptance 2: a stale or uncertain route never causes a duplicate send or a false wake.
//! Uncertain T3 outcomes keep pickup; acknowledged and stale-generation deliveries are never
//! hinted; a receipt for a superseded generation is refused and records nothing.

use super::env::{Env, TASK_ACTIVE, string};
use super::flow;
use crate::suite_pass36_host_delivery::fixtures::PROJECT;
use serde_json::{Value, json};

fn direct(to: &str, body: &str) -> Value {
    json!({"project_id":PROJECT,"body":body,"recipient":{"kind":"session","session_id":to}})
}

#[checklist_test_pg::pg_test]
async fn uncertain_outcomes_keep_pickup_and_acknowledged_notes_are_never_hinted() {
    let env = Env::new().await;
    env.claim(&env.claude, TASK_ACTIVE).await;
    let mut hints = env.net.hints(env.claude.machine(), true).await;
    let args = json!({"project_id":PROJECT,"task_id":TASK_ACTIVE,"body":"Uncertain route"});
    let sent = flow::send_one(&env, &env.sender, &env.claude, args).await;
    flow::expect_hint(&mut hints, &env.claude, &sent).await;
    let before = env.counts().await;
    for reason in ["t3_timeout", "t3_command"] {
        let result = json!({"kind":"refused","reason":reason});
        assert_eq!(
            flow::relay_receipt(&env, &env.claude, &sent, result).await["reason"],
            reason
        );
    }
    let row = flow::delivery(&env, &env.sender, &sent, Some(TASK_ACTIVE)).await;
    flow::assert_unacknowledged(&row, &["refused", "refused"]);
    assert_eq!(
        env.counts().await,
        before,
        "an uncertain outcome sends nothing again"
    );
    let item = flow::actionable(&env, &env.claude, &sent)
        .await
        .expect("pickup survives");
    assert_eq!(item["delivery_count"], 1, "{item}");
    // A note the recipient acknowledges before the host reads its page is never hinted.
    let early = env
        .ok(
            &env.sender,
            "message_send",
            direct(env.claude.id(), "Read early"),
        )
        .await;
    let early_delivery = early["data"]["deliveries"][0]["id"].clone();
    let ack = json!({"project_id":PROJECT,"delivery_id":early_delivery});
    env.ok(&env.claude, "message_ack", ack).await;
    let sentinel = flow::sentinel(&env, &env.sender, &env.claude, "after early ack").await;
    flow::expect_hint(&mut hints, &env.claude, &sentinel).await;
}

#[checklist_test_pg::pg_test]
async fn superseded_generation_receipt_is_refused_and_pickup_has_one_copy() {
    let env = Env::new().await;
    let mut hints = env.net.hints(env.claude.machine(), true).await;
    let sent = flow::send_one(
        &env,
        &env.sender,
        &env.claude,
        direct(env.claude.id(), "Gen one"),
    )
    .await;
    flow::expect_hint(&mut hints, &env.claude, &sent).await;
    let unsent = env
        .ok(
            &env.sender,
            "message_send",
            direct(env.claude.id(), "Queued at gen one"),
        )
        .await;
    let rebound = env.reenroll(&env.claude).await;
    let generation: i64 = rebound.issuer_generation.parse().unwrap();
    assert!(
        generation > env.claude.generation(),
        "re-attestation raises the generation"
    );
    let before = env.counts().await;
    for posted in [env.claude.generation(), generation] {
        let recipient = (env.claude.id(), posted);
        let relayed = json!({"kind":"relayed"});
        let (status, reply) = env
            .net
            .receipt(env.claude.machine(), &sent.delivery, recipient, relayed)
            .await;
        assert_eq!(
            status, 403,
            "superseded delivery generation {posted}: {reply}"
        );
    }
    assert_eq!(
        env.counts().await.0,
        before.0,
        "no message is re-sent on re-attestation"
    );
    assert_no_receipts_recorded(&env, &sent.delivery).await;
    // Neither the hinted nor the never-hinted gen-one note wakes the re-attested conversation:
    // the only frame before the gen-two sentinel is the sentinel itself.
    let frames = sentinel_frames(&env, &mut hints, generation).await;
    assert_eq!(
        frames.len(),
        1,
        "no re-wake after re-attestation: {frames:?}"
    );
    for message in [string(&unsent["data"]["id"]), sent.message.clone()] {
        one_pickup_copy(&env, &rebound, &message).await;
    }
}

/// Send a sentinel to the re-attested session and return every frame up to and including it.
async fn sentinel_frames(env: &Env, hints: &mut super::net::Hints, generation: i64) -> Vec<Value> {
    let sentinel = flow::sentinel(env, &env.sender, &env.claude, "gen two").await;
    let frames = flow::frames_until(hints, &sentinel).await;
    let last = frames.last().unwrap();
    assert_eq!(last["wake"]["recipient_generation"], generation, "{last}");
    frames
}

/// The re-attested conversation picks up exactly one actionable copy of an earlier note.
async fn one_pickup_copy(
    env: &Env,
    rebound: &checklist_store_identity::Credentials,
    message: &str,
) {
    let inbox = env
        .net
        .ok(
            rebound,
            "session_inbox",
            json!({"project_id":PROJECT,"view":"actionable"}),
        )
        .await;
    let items = inbox["items"].as_array().unwrap();
    let copies = items
        .iter()
        .filter(|item| item["message_id"] == message)
        .count();
    assert_eq!(
        copies, 1,
        "exactly one actionable copy of {message}: {inbox}"
    );
}

/// Confirm the 403 superseded-generation attempts wrote zero route receipts to the delivery.
async fn assert_no_receipts_recorded(env: &Env, delivery_id: &str) {
    let (outcome, details) = env.delivery_record(delivery_id).await;
    assert_eq!(outcome, "never_dispatched", "{details}");
    assert!(
        details
            .get("route_receipts")
            .and_then(Value::as_array)
            .is_none_or(Vec::is_empty),
        "superseded 403 receipts must not be recorded: {details}"
    );
    assert!(
        details.get("transport_receipt").is_none(),
        "superseded 403 receipt must not set transport_receipt: {details}"
    );
}
