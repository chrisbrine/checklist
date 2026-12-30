//! Scenario (d): the ticket holder changes (claim handoff) between preview and send. The stale
//! `mention_target` refuses with `RECIPIENT_CHANGED` and saves nothing; a fresh preview
//! names the new holder, who alone gets one actionable copy and one wake hint.

use super::env::{Agent, Env, TASK_CHANGE};
use super::flow::{self, Sent};
use crate::suite_pass36_host_delivery::fixtures::PROJECT;
use serde_json::{Value, json};

const BODY: &str = "Dependency ready: the schema migration landed.";

#[checklist_test_pg::pg_test]
async fn changed_holder_refuses_stale_preview_then_delivers_once_to_new_holder() {
    let env = Env::new().await;
    let claim = env.claim(&env.claude, TASK_CHANGE).await;
    let mut claude_hints = env.net.hints(env.claude.machine(), true).await;
    let mut gemini_hints = env.net.hints(env.gemini.machine(), true).await;
    let route = json!({"project_id":PROJECT,"task_id":TASK_CHANGE,"body":BODY});
    let stale = prepare(&env, &env.claude, &route).await;
    hand_off(&env, claim, &env.gemini).await;
    let before = env.counts().await;
    let mut stale_send = route.clone();
    stale_send["purpose"] = json!("dependency_ready");
    stale_send["mention_target"] = stale;
    let code = env.err_code(&env.sender, "message_send", stale_send).await;
    assert_eq!(code, "RECIPIENT_CHANGED");
    assert_eq!(
        env.counts().await,
        before,
        "a refused stale send saves no message or delivery"
    );
    let mut fresh = route.clone();
    fresh["purpose"] = json!("dependency_ready");
    fresh["mention_target"] = prepare(&env, &env.gemini, &route).await;
    let sent = flow::send_one(&env, &env.sender, &env.gemini, fresh).await;
    let (messages, deliveries) = env.counts().await;
    assert_eq!((messages, deliveries), (before.0 + 1, before.1 + 1));
    // The handoff offer is a protected notice that correctly wakes the new holder first.
    let frames = flow::frames_until(&mut gemini_hints, &sent).await;
    assert_eq!(frames.len(), 2, "handoff notice, then the note: {frames:?}");
    assert_eq!(
        frames[0]["wake"]["context"]["notice_kind"], "handoff",
        "{frames:?}"
    );
    assert!(
        flow::actionable(&env, &env.claude, &sent).await.is_none(),
        "displaced holder gets nothing"
    );
    let item = flow::actionable(&env, &env.gemini, &sent)
        .await
        .expect("new holder copy");
    assert_eq!(item["delivery_count"], 1, "{item}");
    displaced_host_never_woken(&env, &mut claude_hints, &sent).await;
}

/// Preview the ticket route and require exactly `holder` as its only recipient.
async fn prepare(env: &Env, holder: &Agent, route: &Value) -> Value {
    let preview = env
        .ok(&env.sender, "message_mentions_prepare", route.clone())
        .await;
    let data = &preview["data"];
    let recipients = data["recipients"].as_array().unwrap();
    assert_eq!(recipients.len(), 1, "{data}");
    assert_eq!(recipients[0]["session_id"], holder.id(), "{data}");
    assert_eq!(recipients[0]["roles"], json!(["handler"]), "{data}");
    data["mention_target"].clone()
}

/// The Claude holder hands its claim to `who`, which accepts and becomes the only handler.
/// (`takeover_claim` is offered only for a recoverable claim, not over an active holder.)
async fn hand_off(env: &Env, (attempt, token): (String, String), who: &Agent) {
    let offer = json!({"project_id":PROJECT,"attempt_id":attempt,"claim_token":token,
        "target_session_id":who.id(),"summary":"CL-664 changed-recipient fixture"});
    let offer = env.ok(&env.claude, "work_handoff_offer", offer).await;
    let accept = json!({"project_id":PROJECT,"offer_id":offer["data"]["id"]});
    env.ok(who, "work_handoff_accept", accept).await;
    let context = env
        .ok(
            who,
            "task_context",
            json!({"project_id":PROJECT,"task_id":TASK_CHANGE}),
        )
        .await;
    assert_eq!(context["handler"]["session_id"], who.id(), "{context}");
}

/// The displaced holder's host never sees the redirected note before its later sentinel.
async fn displaced_host_never_woken(env: &Env, hints: &mut super::net::Hints, sent: &Sent) {
    let sentinel = flow::sentinel(env, &env.sender, &env.claude, "after handoff").await;
    let frames = flow::frames_until(hints, &sentinel).await;
    assert!(
        frames
            .iter()
            .all(|hint| hint["message_id"] != sent.message.as_str()),
        "{frames:?}"
    );
}
