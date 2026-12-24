//! Delivery item formatting and action builders for `my_work` (CL-643, CL-721).

use super::super::delivery::DeduplicatedDelivery;
use serde_json::{Value, json};

fn base_delivery(d: &DeduplicatedDelivery) -> Value {
    let mut v = d.primary.fields.clone();
    v["delivery_ids"] = json!(d.delivery_ids);
    v["delivery_count"] = json!(d.delivery_count);
    v["delivery_state"] = json!(if d.has_unread {
        "queued"
    } else {
        &d.primary.delivery_state
    });
    v["acknowledged"] = json!(!d.has_unread);
    v
}

fn dir_action(f: &Value) -> Value {
    f["task_id"].as_str().map_or_else(
        || f["read_route"].clone(),
        |tid| json!({"tool": "task_context", "kind": "read", "arguments": {"project_id": f["project_id"], "task_id": tid}}),
    )
}

fn reply_action(f: &Value) -> Value {
    let mut args = json!({"project_id": f["project_id"], "reply_to": f["message_id"]});
    if let Some(tid) = f["task_id"].as_str() {
        args["task_id"] = json!(tid);
    } else if let Some(tr) = f["triage_id"].as_str() {
        args["triage_id"] = json!(tr);
    }
    json!({"tool": "message_send", "kind": "command", "arguments": args})
}

pub(super) fn msg_row(d: &DeduplicatedDelivery, attn: bool) -> Value {
    let mut v = base_delivery(d);
    v["expects_reply"] = json!(d.expects_reply);
    v["attention_level"] = json!(if attn { "needs_attention" } else { "ordinary" });
    v["next_action"] = if d.has_unread {
        json!({"tool": "message_ack", "kind": "command", "arguments": {"project_id": v["project_id"], "delivery_id": v["delivery_id"]}})
    } else if d.expects_reply {
        reply_action(&v)
    } else {
        dir_action(&v)
    };
    v
}

pub(super) fn attn_item(d: &DeduplicatedDelivery, is_dir: bool) -> Value {
    let mut v = base_delivery(d);
    let (kind, rank, title, role) = if is_dir {
        ("owner_direction", 1, "Owner direction", "implementer")
    } else {
        ("expected_reply", 5, "Expected reply", "recipient")
    };
    v["kind"] = json!(kind);
    v["priority_rank"] = json!(rank);
    if v["title"].is_null() {
        v["title"] = json!(title);
    }
    v["responsible_role"] = json!(d.primary.recipient_role.as_deref().unwrap_or(role));
    v["reason"] = json!(match (is_dir, d.has_unread) {
        (true, true) => "Unread owner direction requires review and acknowledgment.",
        (true, false) => "Acknowledged owner direction is not yet addressed.",
        (false, true) => "Unread message expects a linked reply.",
        (false, false) =>
            "Message expects a linked reply; acknowledgment alone did not satisfy it.",
    });
    v["next_action"] = if is_dir {
        dir_action(&v)
    } else {
        reply_action(&v)
    };
    v
}

pub(super) fn incomplete_rec(p: Option<&str>, u: bool, r: &str, c: Option<&Value>) -> Value {
    json!({
        "kind": "incomplete_scan", "complete": false, "urgent_candidates_unchecked": u,
        "project_id": p, "task_id": null, "key": null, "title": null,
        "responsible_role": "recipient", "reason": r, "next_action": c
    })
}

pub(super) fn fmt_rec(item: &Value, unchecked: bool) -> Value {
    json!({
        "kind": item["kind"].as_str().or(item["claim_state"].as_str()).unwrap_or("work"),
        "complete": !unchecked, "urgent_candidates_unchecked": unchecked,
        "project_id": item["project_id"], "task_id": item["task_id"], "key": item["key"],
        "title": item["title"].as_str().or(item["name"].as_str()),
        "responsible_role": item["responsible_role"], "reason": item["reason"], "next_action": item["next_action"]
    })
}
