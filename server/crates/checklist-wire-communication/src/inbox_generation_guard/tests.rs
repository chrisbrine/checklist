use super::*;
use crate::inbox_projection::build_inbox_item;

fn sample_message(expects_reply: bool, human_answer: bool) -> Value {
    let mut msg = json!({
        "id": "msg-1",
        "project_id": "proj-1",
        "task_id": "task-1",
        "origin": "agent",
        "kind": "note",
        "body": "Status note",
        "requires_action": false,
        "addressed": false,
    });
    if expects_reply {
        msg["expected_response"] = json!({
            "state": "pending",
            "recipients": [{"session_id": "sess-1", "state": "pending"}],
        });
    }
    if human_answer {
        msg["protected_notice"] = json!("human_request_answer");
    }
    msg
}

fn sample_delivery(id: &str, generation: &str, state: &str) -> Value {
    json!({
        "id": id,
        "project_id": "proj-1",
        "message_id": "msg-1",
        "recipient_session_id": "sess-1",
        "recipient_authorization_generation": generation,
        "state": state,
        "acknowledged_at": Value::Null,
    })
}

fn allowed_proj() -> BTreeSet<String> {
    BTreeSet::from(["proj-1".to_owned()])
}

fn counts_for(item: &Value, reasons: &[String], allowed: &BTreeSet<String>, stale: i64) -> Value {
    let deliveries = item["deliveries"].as_array().unwrap();
    guarded_pending_counts(
        &[(deliveries.as_slice(), reasons)],
        3,
        Some(allowed),
        (false, 200),
        stale,
    )
}

#[test]
fn stale_generation_delivery_never_emits_message_ack_or_unread_counts() {
    let msg = sample_message(false, true);
    let stale = sample_delivery("del-gen2", "2", "queued");
    let (mut item, mut reasons) =
        build_inbox_item("proj-1", "msg-1", msg, vec![stale], "sess-1", None);
    assert_eq!(item["next_actions"][0]["tool"], "message_ack");

    let allowed = allowed_proj();
    sanitize_item(&mut item, &mut reasons, 3, Some(&allowed));

    assert!(reasons.is_empty(), "stale reasons must clear: {reasons:?}");
    assert_eq!(item["action_reasons"], json!([]));
    assert_eq!(item["next_actions"], json!([]));

    let counts = counts_for(&item, &reasons, &allowed, 1);
    assert_eq!(counts["unread_deliveries"], 0);
    assert_eq!(counts["unread_messages"], 0);
    assert_eq!(counts["human_answers"], 0);
    assert_eq!(counts["actionable_messages"], 0);
    assert_eq!(counts["stale_generation_pending_resume"], 1);
}

#[test]
fn mixed_stale_and_current_deliveries_ack_only_current_generation() {
    let msg = sample_message(true, false);
    let stale = sample_delivery("del-gen2", "2", "queued");
    let current = sample_delivery("del-gen3", "3", "queued");
    let (mut item, mut reasons) = build_inbox_item(
        "proj-1",
        "msg-1",
        msg,
        vec![stale, current],
        "sess-1",
        Some("triage_orchestrator"),
    );
    assert_eq!(
        item["next_actions"][0]["arguments"]["delivery_id"],
        "del-gen2"
    );

    let allowed = allowed_proj();
    sanitize_item(&mut item, &mut reasons, 3, Some(&allowed));

    let actions = item["next_actions"].as_array().unwrap();
    assert_eq!(actions.len(), 2);
    assert_eq!(actions[0]["tool"], "message_ack");
    assert_eq!(actions[0]["arguments"]["delivery_id"], "del-gen3");
    assert_eq!(actions[1]["tool"], "message_send");

    let counts = counts_for(&item, &reasons, &allowed, 0);
    assert_eq!(counts["unread_deliveries"], 1);
    assert_eq!(counts["unread_messages"], 1);
    assert_eq!(counts["expects_reply"], 1);
    assert_eq!(counts["actionable_messages"], 1);
    assert!(counts.get("stale_generation_pending_resume").is_none());
}

#[test]
fn disallowed_project_suppresses_message_ack_while_preserving_expects_reply() {
    let msg = sample_message(true, false);
    let current = sample_delivery("del-gen3", "3", "queued");
    let (mut item, mut reasons) =
        build_inbox_item("proj-1", "msg-1", msg, vec![current], "sess-1", None);
    let empty = BTreeSet::new();

    sanitize_item(&mut item, &mut reasons, 3, Some(&empty));

    assert!(!reasons.iter().any(|r| r == "unread"));
    assert!(reasons.iter().any(|r| r == "expects_reply"));
    let actions = item["next_actions"].as_array().unwrap();
    assert_eq!(actions.len(), 1);
    assert_eq!(actions[0]["tool"], "message_send");
}
