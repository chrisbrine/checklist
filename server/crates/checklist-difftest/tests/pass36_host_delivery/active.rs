//! Scenario (a): active T3 container recipients (Claude and Gemini) get one bounded wake hint,
//! a `relayed` receipt that never acknowledges, an exact read, an explicit ack and a reply.

use super::env::{Agent, Env, TASK_ACTIVE, TASK_LATE};
use super::flow::{self, Sent};
use crate::fixtures::PROJECT;
use checklist_domain::communication::container_relay::WakeContext;
use serde_json::{Value, json};

const BODY: &str =
    "Please confirm the delivery schema before the cutover.\nSecond line of context.";

#[tokio::test]
async fn active_container_recipients_wake_once_then_read_ack_and_reply() {
    let env = Env::new().await;
    env.claim(&env.claude, TASK_ACTIVE).await;
    let ticket = json!({"project_id":PROJECT,"task_id":TASK_ACTIVE,"body":BODY});
    prove_active(&env, &env.claude, ticket, (TASK_ACTIVE, "HD-1")).await;
    // Ticketless direct notes are excluded from `message_delivery_list` by contract, so the
    // direct Gemini case names its exact recipient on an unheld ticket instead.
    let direct = json!({"project_id":PROJECT,"task_id":TASK_LATE,"body":BODY,
        "recipient":{"kind":"session","session_id":env.gemini.id()}});
    prove_active(&env, &env.gemini, direct, (TASK_LATE, "HD-3")).await;
}

async fn prove_active(env: &Env, to: &Agent, route: Value, (task, key): (&str, &str)) {
    let mut rich = env.net.hints(to.machine(), true).await;
    let mut legacy = env.net.hints(to.machine(), false).await;
    let token = prepare_native(env, to, &route).await;
    let mut args = route.clone();
    let extra = json!({"purpose":"question","action_requested":"Confirm the schema",
        "expects_reply":true,"mention_target":token});
    args.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    let sent = flow::send_one(env, &env.sender, to, args).await;
    assert_eq!(sent.reply["data"]["expected_response"]["state"], "pending");
    let legacy_hint = flow::expect_hint(&mut legacy, to, &sent).await;
    flow::assert_legacy_wake(&legacy_hint, to, &sent);
    assert_eq!(legacy_hint["wake"]["ticket_key"], key);
    let rich_hint = flow::expect_hint(&mut rich, to, &sent).await;
    assert_wake_context(&rich_hint, key);
    relayed_is_not_acknowledged(env, to, &sent, task).await;
    read_ack_and_reply(env, to, &sent, (task, route["recipient"].is_object())).await;
}

/// The sender previews the recipient and its native-notification capability before sending.
async fn prepare_native(env: &Env, to: &Agent, route: &Value) -> Value {
    let preview = env
        .ok(&env.sender, "message_mentions_prepare", route.clone())
        .await;
    let data = &preview["data"];
    assert_eq!(
        data["delivery_capability"], "native_notification_possible",
        "{data}"
    );
    let recipients = data["recipients"].as_array().unwrap();
    assert_eq!(recipients.len(), 1, "{data}");
    assert_eq!(recipients[0]["session_id"], to.id());
    assert_eq!(
        recipients[0]["authorization_generation"],
        to.generation().to_string()
    );
    assert_eq!(
        recipients[0]["delivery_capability"],
        "native_notification_possible"
    );
    assert_eq!(recipients[0]["push_available"], false);
    data["mention_target"].clone()
}

/// The opted-in stream carries bounded, sanitized context; the legacy stream never does.
fn assert_wake_context(hint: &Value, key: &str) {
    let context: WakeContext = serde_json::from_value(hint["wake"]["context"].clone()).unwrap();
    assert_eq!(
        context,
        context.sanitized(),
        "context arrives already sanitized"
    );
    assert_eq!(context.subject_key.as_deref(), Some(key));
    assert_eq!(context.subject_kind.as_deref(), Some("ticket"));
    assert_eq!(context.origin.as_deref(), Some("agent"));
    assert_eq!(context.notice_kind.as_deref(), Some("agent_note"));
    let excerpt = context.body_excerpt.unwrap();
    assert!(
        BODY.starts_with(&excerpt) || excerpt.starts_with("Please confirm"),
        "{excerpt}"
    );
    assert!(excerpt.len() <= 400 && !context.body_truncated);
}

/// A `relayed` host receipt is transport evidence only: the delivery stays queued.
async fn relayed_is_not_acknowledged(env: &Env, to: &Agent, sent: &Sent, task: &str) {
    let receipt = flow::relay_receipt(env, to, sent, json!({"kind":"relayed"})).await;
    assert_eq!(
        receipt,
        json!({"route":"t3_thread_send","result":"relayed"})
    );
    let row = flow::delivery(env, &env.sender, sent, Some(task)).await;
    assert_eq!(row["recipient_session_id"], to.id());
    assert_eq!(row["external_outcome"], "never_dispatched", "{row}");
    flow::assert_unacknowledged(&row, &["relayed"]);
}

async fn read_ack_and_reply(env: &Env, to: &Agent, sent: &Sent, (task, direct): (&str, bool)) {
    flow::open_exact(env, to, sent, BODY).await;
    let item = flow::actionable(env, to, sent)
        .await
        .expect("still actionable after reads");
    assert_eq!(item["delivery_count"], 1, "{item}");
    let row = flow::delivery(env, &env.sender, sent, Some(task)).await;
    flow::assert_unacknowledged(&row, &["relayed"]);
    assert_eq!(flow::outstanding(env, &env.sender).await, 1);
    flow::ack(env, to, sent).await;
    let row = flow::delivery(env, &env.sender, sent, Some(task)).await;
    flow::assert_acknowledged(&row, &["relayed"]);
    assert_eq!(
        flow::outstanding(env, &env.sender).await,
        1,
        "ack never answers a question"
    );
    reply(env, to, sent, (task, direct)).await;
}

/// The recipient answers; only the reply, never the ack, clears the expected response.
async fn reply(env: &Env, to: &Agent, sent: &Sent, (task, direct): (&str, bool)) {
    let mut reply = json!({"project_id":PROJECT,"task_id":task,"reply_to":sent.message,"body":"Schema confirmed."});
    if direct {
        // A non-holder recipient cannot answer with plain `reply_to` on an unheld ticket; it must
        // address the sender as `recipient`.
        assert_eq!(
            env.err_code(to, "message_send", reply.clone()).await,
            "FORBIDDEN"
        );
        reply["recipient"] = json!({"kind":"session","session_id":env.sender.id()});
    }
    let answered = env.ok(to, "message_send", reply).await;
    assert_eq!(
        answered["data"]["reply_to"],
        sent.message.as_str(),
        "{answered}"
    );
    assert_eq!(flow::outstanding(env, &env.sender).await, 0);
}
