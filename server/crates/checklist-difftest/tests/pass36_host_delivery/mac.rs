//! macOS desktop session (Claude Desktop class on adama): MCP pickup, inbox and ack work; the
//! hint stream carries only the two-field desktop frame (no container wake, with or without
//! the context header); the container receipt route refuses a desktop recipient. Native
//! desktop relay effects stay with their historical Mac qualification, not this server gate.

use super::env::{Env, TASK_LATE};
use super::flow;
use crate::suite_pass36_host_delivery::fixtures::PROJECT;
use serde_json::json;

#[checklist_test_pg::pg_test]
async fn mac_desktop_session_uses_pickup_and_never_takes_a_container_wake() {
    let env = Env::new().await;
    let mut legacy = env.net.hints(env.mac.machine(), false).await;
    let mut rich = env.net.hints(env.mac.machine(), true).await;
    let route = json!({"project_id":PROJECT,"task_id":TASK_LATE,"body":"Mac desktop check",
        "recipient":{"kind":"session","session_id":env.mac.id()}});
    let preview = env
        .ok(&env.sender, "message_mentions_prepare", route.clone())
        .await;
    let recipient = &preview["data"]["recipients"][0];
    assert_eq!(recipient["session_id"], env.mac.id(), "{preview}");
    assert_eq!(
        recipient["delivery_capability"], "native_notification_possible",
        "{preview}"
    );
    assert!(
        recipient["capability_reason"]
            .as_str()
            .unwrap()
            .contains("Desktop"),
        "{recipient}"
    );
    let sent = flow::send_one(&env, &env.sender, &env.mac, route).await;
    for stream in [&mut legacy, &mut rich] {
        let hint = flow::expect_hint(stream, &env.mac, &sent).await;
        assert_eq!(
            hint,
            json!({"recipient_session_id":env.mac.id(),"message_id":sent.message})
        );
    }
    let recipient = (env.mac.id(), env.mac.generation());
    let relayed = json!({"kind":"relayed"});
    let (status, reply) = env
        .net
        .receipt(env.mac.machine(), &sent.delivery, recipient, relayed)
        .await;
    assert_eq!(
        status, 403,
        "a desktop recipient has no container route: {reply}"
    );
    let row = flow::delivery(&env, &env.sender, &sent, Some(TASK_LATE)).await;
    flow::assert_unacknowledged(&row, &[]);
    let item = flow::actionable(&env, &env.mac, &sent)
        .await
        .expect("Mac pickup");
    assert_eq!(item["delivery_count"], 1, "{item}");
    flow::ack(&env, &env.mac, &sent).await;
    let row = flow::delivery(&env, &env.sender, &sent, Some(TASK_LATE)).await;
    flow::assert_acknowledged(&row, &[]);
}
