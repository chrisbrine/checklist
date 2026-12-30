//! Scenario (b): a pickup-only T3 Codex recipient and an offline recipient. The preview says
//! so, exactly one actionable delivery is saved, the host refuses the wake with an explicit
//! receipt instead of faking one, and the recipient later picks up and acknowledges over MCP.

use super::env::{Env, TASK_PICKUP};
use super::flow::{self, Sent};
use crate::suite_pass36_host_delivery::fixtures::PROJECT;
use serde_json::json;

const BODY: &str = "Blocker: the migration column is missing in staging.";

#[checklist_test_pg::pg_test]
async fn pickup_only_codex_recipient_is_never_woken_and_picks_up_over_mcp() {
    let env = Env::new().await;
    env.claim(&env.codex, TASK_PICKUP).await;
    let mut hints = env.net.hints(env.codex.machine(), true).await;
    let route = json!({"project_id":PROJECT,"task_id":TASK_PICKUP,"body":BODY});
    let preview = env
        .ok(&env.sender, "message_mentions_prepare", route.clone())
        .await;
    let data = &preview["data"];
    assert_eq!(data["delivery_capability"], "pickup_only", "{data}");
    assert_eq!(data["recipients"].as_array().unwrap().len(), 1, "{data}");
    let recipient = &data["recipients"][0];
    assert_eq!(recipient["session_id"], env.codex.id());
    assert_eq!(recipient["delivery_capability"], "pickup_only");
    assert!(
        recipient["capability_reason"]
            .as_str()
            .unwrap()
            .contains("Codex"),
        "{recipient}"
    );
    let mut args = route;
    args["purpose"] = json!("blocker");
    args["mention_target"] = data["mention_target"].clone();
    let sent = flow::send_one(&env, &env.sender, &env.codex, args).await;
    // The server still hints the Codex host; the relay refuses before any T3 command.
    let hint = flow::expect_hint(&mut hints, &env.codex, &sent).await;
    flow::assert_legacy_wake(&strip_context(hint), &env.codex, &sent);
    let refusal = json!({"kind":"refused","reason":"codex_unsupported"});
    let receipt = flow::relay_receipt(&env, &env.codex, &sent, refusal).await;
    assert_eq!(receipt["reason"], "codex_unsupported");
    let row = flow::delivery(&env, &env.sender, &sent, Some(TASK_PICKUP)).await;
    flow::assert_unacknowledged(&row, &["refused"]);
    assert_eq!(row["external_outcome"], "never_dispatched", "{row}");
    pick_up_later(&env, &sent).await;
}

fn strip_context(mut hint: serde_json::Value) -> serde_json::Value {
    let context = hint["wake"].as_object_mut().unwrap().remove("context");
    assert!(
        context.is_some(),
        "the opted-in Codex host still gets bounded context"
    );
    hint
}

async fn pick_up_later(env: &Env, sent: &Sent) {
    let item = flow::actionable(env, &env.codex, sent)
        .await
        .expect("saved for pickup");
    assert_eq!(item["delivery_count"], 1, "{item}");
    assert_eq!(item["message"]["body"], BODY, "{item}");
    flow::ack(env, &env.codex, sent).await;
    let row = flow::delivery(env, &env.sender, sent, Some(TASK_PICKUP)).await;
    flow::assert_acknowledged(&row, &["refused"]);
    assert!(
        flow::actionable(env, &env.codex, sent).await.is_none(),
        "acknowledged leaves actionable"
    );
}

#[checklist_test_pg::pg_test]
async fn offline_recipient_is_reported_unavailable_and_gets_no_delivery_or_wake() {
    let env = Env::new().await;
    env.disconnect(&env.gemini).await;
    let route = json!({"project_id":PROJECT,"body":BODY,
        "recipient":{"kind":"session","session_id":env.gemini.id()}});
    let preview = env
        .ok(&env.sender, "message_mentions_prepare", route.clone())
        .await;
    let data = &preview["data"];
    assert!(data["recipients"].as_array().unwrap().is_empty(), "{data}");
    let excluded = &data["exclusions"][0];
    assert_eq!(excluded["session_id"], env.gemini.id(), "{data}");
    assert_eq!(excluded["delivery_capability"], "unavailable", "{data}");
    let before = env.counts().await;
    let code = env.err_code(&env.sender, "message_send", route).await;
    assert_eq!(
        code, "FORBIDDEN",
        "an offline explicit recipient is refused before saving"
    );
    assert_eq!(env.counts().await, before, "refused send saved nothing");
    assert_offline_never_hinted(&env).await;
}

/// The offline host's stream stays silent: the next frame is the Claude sentinel only.
async fn assert_offline_never_hinted(env: &Env) {
    let mut gemini = env.net.hints(env.gemini.machine(), true).await;
    let mut claude = env.net.hints(env.claude.machine(), true).await;
    let note = json!({"project_id":PROJECT,"body":"Offline check",
        "recipient":{"kind":"session","session_id":env.gemini.id()}});
    env.err_code(&env.sender, "message_send", note).await;
    let sentinel = flow::sentinel(env, &env.sender, &env.claude, "after offline").await;
    flow::expect_hint(&mut claude, &env.claude, &sentinel).await;
    gemini.assert_silent().await;
}
