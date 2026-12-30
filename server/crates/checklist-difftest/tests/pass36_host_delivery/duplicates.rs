//! Acceptance 2: one actionable copy per intended participant, receipt replay and exact
//! `command_id` replay never duplicate, and no read or transport result acknowledges.

use super::env::{Env, TASK_ACTIVE};
use super::flow::{self, Sent};
use crate::suite_pass36_host_delivery::fixtures::PROJECT;
use checklist_store_admission::Admission;
use serde_json::{Value, json};

#[checklist_test_pg::pg_test]
async fn overlapping_roles_get_one_copy_and_replays_never_duplicate() {
    let env = Env::new().await;
    // Claude is the Triage orchestrator, the ticket holder and an attached session at once.
    env.orchestrate(&env.claude, TASK_ACTIVE).await;
    env.claim(&env.claude, TASK_ACTIVE).await;
    let attach = json!({"project_id":PROJECT,"task_id":TASK_ACTIVE});
    env.ok(&env.claude, "session_attach_task", attach.clone())
        .await;
    env.ok(&env.claude, "session_attach_task", attach).await;
    let mut hints = env.net.hints(env.claude.machine(), true).await;
    let route = json!({"project_id":PROJECT,"task_id":TASK_ACTIVE,"body":"Overlap check"});
    let preview = env
        .ok(&env.sender, "message_mentions_prepare", route.clone())
        .await;
    let recipients = preview["data"]["recipients"].as_array().unwrap();
    assert_eq!(recipients.len(), 1, "{preview}");
    assert_eq!(recipients[0]["deduplicated"], true, "{preview}");
    let roles = recipients[0]["roles"].as_array().unwrap();
    assert!(
        roles.contains(&json!("handler")) && roles.contains(&json!("triage_orchestrator")),
        "{preview}"
    );
    let admission = env.net.admit(&env.sender.session).await;
    let sent =
        flow::send_admitted(&env, (&env.sender, &env.claude), route.clone(), &admission).await;
    flow::expect_hint(&mut hints, &env.claude, &sent).await;
    receipt_replay_deduplicates(&env, &sent).await;
    command_replay_returns_original(&env, &sent, route, &admission).await;
    let sentinel = flow::sentinel(&env, &env.sender, &env.claude, "after replays").await;
    flow::expect_hint(&mut hints, &env.claude, &sentinel).await;
    nothing_but_ack_acknowledges(&env, &sent).await;
}

/// Identical host receipts are recorded once; a late uncertain result after `relayed` is
/// answered with the settled receipt and records nothing new.
async fn receipt_replay_deduplicates(env: &Env, sent: &Sent) {
    let before = env.counts().await;
    let (timeout, relayed) = (
        json!({"kind":"refused","reason":"t3_timeout"}),
        json!({"kind":"relayed"}),
    );
    for result in [timeout.clone(), timeout.clone(), relayed.clone(), relayed] {
        flow::relay_receipt(env, &env.claude, sent, result).await;
    }
    let late = flow::relay_receipt(env, &env.claude, sent, timeout).await;
    assert_eq!(
        late["result"], "relayed",
        "settled receipt wins over a late result: {late}"
    );
    let row = flow::delivery(env, &env.sender, sent, Some(TASK_ACTIVE)).await;
    flow::assert_unacknowledged(&row, &["refused", "relayed"]);
    assert_eq!(
        env.counts().await,
        before,
        "receipts never add messages or deliveries"
    );
}

/// Replaying the original command ID with identical input returns the original message.
async fn command_replay_returns_original(
    env: &Env,
    sent: &Sent,
    route: Value,
    admission: &Admission,
) {
    let before = env.counts().await;
    let replay = env
        .net
        .admitted(&env.sender.session, "message_send", route, admission)
        .await;
    env.net.commit();
    assert_ne!(replay["isError"], true, "{replay}");
    let replay = &replay["structuredContent"];
    assert_eq!(replay["command_id"], sent.reply["command_id"], "{replay}");
    assert_eq!(replay["data"]["id"], sent.message.as_str(), "{replay}");
    assert_eq!(
        replay["data"]["deliveries"][0]["id"],
        sent.delivery.as_str(),
        "{replay}"
    );
    assert_eq!(
        env.counts().await,
        before,
        "replay creates no second message or delivery"
    );
}

/// Reads, summaries and transport receipts leave the delivery unacknowledged.
async fn nothing_but_ack_acknowledges(env: &Env, sent: &Sent) {
    flow::open_exact(env, &env.claude, sent, "Overlap check").await;
    for tool in ["changes_list", "my_work"] {
        env.ok(&env.claude, tool, json!({"project_id":PROJECT}))
            .await;
    }
    let row = flow::delivery(env, &env.sender, sent, Some(TASK_ACTIVE)).await;
    flow::assert_unacknowledged(&row, &["refused", "relayed"]);
    flow::ack(env, &env.claude, sent).await;
    let row = flow::delivery(env, &env.sender, sent, Some(TASK_ACTIVE)).await;
    flow::assert_acknowledged(&row, &["refused", "relayed"]);
}
