//! Scenario (c): a reply before acknowledgment and a late explicit acknowledgment. Reads,
//! replies, transport receipts and work summaries never acknowledge; the late `message_ack`
//! completes the correlated timeline queued → relayed → acknowledged.

use super::env::{Env, TASK_LATE};
use super::flow::{self, Sent};
use crate::suite_pass36_host_delivery::fixtures::PROJECT;
use serde_json::json;

const BODY: &str = "Question: is the retention window still seven days?";

#[checklist_test_pg::pg_test]
async fn reply_reads_and_transport_never_acknowledge_until_late_explicit_ack() {
    let env = Env::new().await;
    env.claim(&env.claude, TASK_LATE).await;
    let mut claude_hints = env.net.hints(env.claude.machine(), true).await;
    let mut sender_hints = env.net.hints(env.sender.machine(), true).await;
    let args = json!({"project_id":PROJECT,"task_id":TASK_LATE,"body":BODY,
        "purpose":"question","expects_reply":true});
    let sent = flow::send_one(&env, &env.sender, &env.claude, args).await;
    flow::expect_hint(&mut claude_hints, &env.claude, &sent).await;
    flow::relay_receipt(&env, &env.claude, &sent, json!({"kind":"relayed"})).await;
    read_everything_without_ack(&env, &sent).await;
    reply_before_ack(&env, &sent).await;
    // The reply queued a delivery to the sender but no wake: the sender host's next hint is
    // the later ordinary note, so the reply never produced a hint frame of its own.
    let sentinel = flow::sentinel(&env, &env.claude, &env.sender, "after reply").await;
    flow::expect_hint(&mut sender_hints, &env.sender, &sentinel).await;
    let row = flow::delivery(&env, &env.sender, &sent, Some(TASK_LATE)).await;
    flow::assert_unacknowledged(&row, &["relayed"]);
    flow::ack(&env, &env.claude, &sent).await;
    let row = flow::delivery(&env, &env.sender, &sent, Some(TASK_LATE)).await;
    flow::assert_acknowledged(&row, &["relayed"]);
    let stages: Vec<_> = row["timeline"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["stage"].clone())
        .collect();
    assert_eq!(stages.first(), Some(&json!("queued")), "{row}");
    assert_eq!(stages.last(), Some(&json!("acknowledged")), "{row}");
}

/// Repeated inbox reads, exact opens, `changes_list` and `my_work` leave the delivery queued.
async fn read_everything_without_ack(env: &Env, sent: &Sent) {
    for _ in 0..3 {
        assert!(flow::actionable(env, &env.claude, sent).await.is_some());
    }
    flow::open_exact(env, &env.claude, sent, BODY).await;
    let history = json!({"project_id":PROJECT,"view":"history","limit":20});
    env.ok(&env.claude, "session_inbox", history).await;
    env.ok(&env.claude, "changes_list", json!({"project_id":PROJECT}))
        .await;
    env.ok(&env.claude, "my_work", json!({"project_id":PROJECT}))
        .await;
    let row = flow::delivery(env, &env.sender, sent, Some(TASK_LATE)).await;
    flow::assert_unacknowledged(&row, &["relayed"]);
}

/// The reply answers the expected response but is not an acknowledgment of the delivery.
async fn reply_before_ack(env: &Env, sent: &Sent) {
    assert_eq!(flow::outstanding(env, &env.sender).await, 1);
    let reply = json!({"project_id":PROJECT,"task_id":TASK_LATE,"reply_to":sent.message,
        "body":"Yes, seven days."});
    let answered = env.ok(&env.claude, "message_send", reply).await;
    let deliveries = answered["data"]["deliveries"].as_array().unwrap();
    assert_eq!(deliveries.len(), 1, "{answered}");
    assert_eq!(
        deliveries[0]["recipient_session_id"],
        env.sender.id(),
        "{answered}"
    );
    env.net.commit();
    assert_eq!(flow::outstanding(env, &env.sender).await, 0);
    let item = flow::actionable(env, &env.claude, sent)
        .await
        .expect("reply keeps it unread");
    assert!(
        item["action_reasons"]
            .as_array()
            .unwrap()
            .contains(&json!("unread")),
        "{item}"
    );
}
