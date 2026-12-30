//! Shared sender, host and recipient steps that correlate message, delivery and host receipts.

use super::env::{Agent, Env, string};
use super::net::Hints;
use crate::suite_pass36_host_delivery::fixtures::PROJECT;
use checklist_store_admission::Admission;
use serde_json::{Value, json};

/// One saved message and its single delivery to the intended recipient.
pub(crate) struct Sent {
    pub(crate) message: String,
    pub(crate) delivery: String,
    pub(crate) reply: Value,
}

/// Send as `who`, raise the committed-change signal and require exactly one delivery to `to`.
pub(crate) async fn send_one(env: &Env, who: &Agent, to: &Agent, args: Value) -> Sent {
    let admission = env.net.admit(&who.session).await;
    send_admitted(env, (who, to), args, &admission).await
}

/// `send_one` under an explicit admission, so the exact command can be replayed later.
pub(crate) async fn send_admitted(
    env: &Env,
    (who, to): (&Agent, &Agent),
    args: Value,
    admission: &Admission,
) -> Sent {
    let result = env
        .net
        .admitted(&who.session, "message_send", args, admission)
        .await;
    assert_ne!(result["isError"], true, "message_send: {result}");
    let reply = result["structuredContent"].clone();
    env.net.commit();
    let data = &reply["data"];
    let deliveries = data["deliveries"].as_array().unwrap();
    assert_eq!(
        deliveries.len(),
        1,
        "one actionable copy per participant: {data}"
    );
    assert_eq!(deliveries[0]["recipient_session_id"], to.id(), "{data}");
    assert_eq!(deliveries[0]["state"], "queued", "{data}");
    Sent {
        message: string(&data["id"]),
        delivery: string(&deliveries[0]["id"]),
        reply: reply.clone(),
    }
}

/// A direct, non-reply note that the next hint on `to`'s host must carry.
pub(crate) async fn sentinel(env: &Env, from: &Agent, to: &Agent, label: &str) -> Sent {
    let args = json!({"project_id":PROJECT,"body":format!("Sentinel {label}"),
        "recipient":{"kind":"session","session_id":to.id()}});
    send_one(env, from, to, args).await
}

/// Read the next hint and require it to name exactly `sent` for `to` at its generation.
pub(crate) async fn expect_hint(hints: &mut Hints, to: &Agent, sent: &Sent) -> Value {
    let hint = hints.next().await;
    assert_eq!(hint["message_id"], sent.message.as_str(), "{hint}");
    assert_eq!(hint["recipient_session_id"], to.id(), "{hint}");
    hint
}

/// Every hint up to and including `sentinel` (bounded), for checks that something never woke.
pub(crate) async fn frames_until(hints: &mut Hints, sentinel: &Sent) -> Vec<Value> {
    let mut frames = Vec::new();
    while frames.len() < 4 {
        let hint = hints.next().await;
        let done = hint["message_id"] == sentinel.message.as_str();
        frames.push(hint);
        if done {
            return frames;
        }
    }
    panic!("sentinel {} missing: {frames:?}", sentinel.message);
}

/// Require the legacy four-field container wake, as deployed hosts without the header parse it.
pub(crate) fn assert_legacy_wake(hint: &Value, to: &Agent, sent: &Sent) {
    let wake = hint["wake"].as_object().expect("container wake");
    let mut keys: Vec<_> = wake.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "created_at",
            "delivery_id",
            "recipient_generation",
            "ticket_key"
        ]
    );
    assert_eq!(wake["delivery_id"], sent.delivery.as_str());
    assert_eq!(wake["recipient_generation"], to.generation());
}

/// The sender's delivery row for `sent`, as `message_delivery_list` reports it.
pub(crate) async fn delivery(env: &Env, who: &Agent, sent: &Sent, task: Option<&str>) -> Value {
    let mut args = json!({"project_id":PROJECT,"message_id":sent.message});
    if let Some(task) = task {
        args["task_id"] = json!(task);
    }
    let list = env.ok(who, "message_delivery_list", args).await;
    let rows = list["deliveries"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{list}");
    assert_eq!(rows[0]["id"], sent.delivery.as_str(), "{list}");
    rows[0].clone()
}

/// Require an unacknowledged delivery whose receipts are exactly `receipts`, in order.
pub(crate) fn assert_unacknowledged(row: &Value, receipts: &[&str]) {
    assert_eq!(row["state"], "queued", "{row}");
    assert_eq!(row["explicitly_received"], false, "{row}");
    let got: Vec<_> = row["route_receipts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["result"].clone())
        .collect();
    assert_eq!(
        got,
        receipts.iter().map(|r| json!(r)).collect::<Vec<_>>(),
        "{row}"
    );
    let timeline = row["timeline"].as_array().unwrap();
    assert_eq!(
        timeline.len(),
        receipts.len() + 1,
        "queued + receipts: {row}"
    );
    assert!(
        timeline
            .iter()
            .all(|stage| stage["proves_receipt"] == false),
        "{row}"
    );
}

/// Post the container relay receipt for `sent` and require the recorded route receipt.
pub(crate) async fn relay_receipt(env: &Env, to: &Agent, sent: &Sent, result: Value) -> Value {
    let recipient = (to.id(), to.generation());
    let (status, reply) = env
        .net
        .receipt(to.machine(), &sent.delivery, recipient, result)
        .await;
    assert_eq!(status, 200, "{reply}");
    assert_eq!(
        reply["data"]["route_receipt"]["route"], "t3_thread_send",
        "{reply}"
    );
    reply["data"]["route_receipt"].clone()
}

/// The recipient's sealed `notification_ref` for `sent` from its pending-note decoration.
pub(crate) async fn notification_ref(env: &Env, to: &Agent, sent: &Sent) -> String {
    let reply = env.ok(to, "project_list", json!({})).await;
    let items = reply["_checklist"]["pending_notes"]["items"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let item = items
        .iter()
        .find(|item| item["delivery_id"] == sent.delivery.as_str());
    let item = item.unwrap_or_else(|| panic!("pending note for {}: {reply}", sent.delivery));
    assert_eq!(item["message_id"], sent.message.as_str(), "{item}");
    string(&item["notification_ref"])
}

/// Open the exact pending note by `notification_ref` and by `delivery_id`; both are reads.
pub(crate) async fn open_exact(env: &Env, to: &Agent, sent: &Sent, body: &str) {
    let pointer = notification_ref(env, to, sent).await;
    for args in [
        json!({"notification_ref":pointer}),
        json!({"project_id":PROJECT,"delivery_id":sent.delivery}),
    ] {
        let opened = env.ok(to, "session_inbox", args).await;
        assert_eq!(opened["view"], "exact", "{opened}");
        assert_eq!(
            opened["item"]["message_id"],
            sent.message.as_str(),
            "{opened}"
        );
        assert_eq!(opened["item"]["message"]["body"], body, "{opened}");
    }
}

/// The recipient's actionable items for `sent`; at most one item may name the message.
pub(crate) async fn actionable(env: &Env, to: &Agent, sent: &Sent) -> Option<Value> {
    let args = json!({"project_id":PROJECT,"view":"actionable"});
    let inbox = env.ok(to, "session_inbox", args).await;
    let items: Vec<_> = inbox["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["message_id"] == sent.message.as_str())
        .cloned()
        .collect();
    assert!(items.len() <= 1, "one actionable item per message: {inbox}");
    items.into_iter().next()
}

/// Explicitly acknowledge `sent` as its recipient.
pub(crate) async fn ack(env: &Env, to: &Agent, sent: &Sent) {
    let args = json!({"project_id":PROJECT,"delivery_id":sent.delivery});
    let acked = env.ok(to, "message_ack", args).await;
    assert_eq!(acked["data"]["state"], "acknowledged", "{acked}");
}

/// Require the acknowledged timeline: queued, each receipt in order, then acknowledged.
/// Prints one correlated trace line (message, delivery, recipient, generation, receipts).
pub(crate) fn assert_acknowledged(row: &Value, receipts: &[&str]) {
    assert_eq!(row["explicitly_received"], true, "{row}");
    let timeline = row["timeline"].as_array().unwrap();
    assert_eq!(timeline.len(), receipts.len() + 2, "{row}");
    assert_eq!(timeline[0]["stage"], "queued", "{row}");
    let last = timeline.last().unwrap();
    assert_eq!(
        (last["stage"].as_str(), last["proves_receipt"].as_bool()),
        (Some("acknowledged"), Some(true))
    );
    let stages: Vec<_> = timeline
        .iter()
        .map(|s| (&s["stage"], &s["status"]))
        .collect();
    let trace = json!({"message_id":row["message_id"],"delivery_id":row["id"],
        "recipient_session_id":row["recipient_session_id"],"recipient_role":row["recipient_role"],
        "recipient_authorization_generation":row["recipient_authorization_generation"],
        "route_receipts":row["route_receipts"],"timeline":stages,"state":row["state"]});
    eprintln!("CL-664 trace {trace}");
}

/// The sender's open expected-reply count.
pub(crate) async fn outstanding(env: &Env, who: &Agent) -> i64 {
    let work = env.ok(who, "my_work", json!({"project_id":PROJECT})).await;
    work["counts"]["outstanding_replies"].as_i64().unwrap()
}
