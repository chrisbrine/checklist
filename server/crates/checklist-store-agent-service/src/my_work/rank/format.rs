//! Delivery and CL-821 coordination item formatting for `my_work` (CL-643, CL-721, CL-722, CL-821).

use super::super::delivery::DeduplicatedDelivery;
use checklist_store_core::next_actions::{
    CallerCapabilities, format_attention_delivery, format_delivery_row,
};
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

pub(super) fn msg_row(d: &DeduplicatedDelivery, attn: bool, caps: &CallerCapabilities) -> Value {
    let mut v = base_delivery(d);
    v["expects_reply"] = json!(d.expects_reply);
    v["attention_level"] = json!(if attn { "needs_attention" } else { "ordinary" });
    format_delivery_row(&mut v, d.has_unread, d.expects_reply, caps);
    v
}

pub(super) fn attn_item(
    d: &DeduplicatedDelivery,
    is_dir: bool,
    caps: &CallerCapabilities,
) -> Value {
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
    v["responsible_role"] = json!(d.primary.reply_role.or(d.primary.recipient_role.as_deref()).unwrap_or(role));
    v["reason"] = json!(match (is_dir, d.has_unread) {
        (true, true) => "Unread owner direction requires review and acknowledgment.",
        (true, false) => "Acknowledged owner direction is not yet addressed.",
        (false, true) => "Unread message expects a linked reply.",
        (false, false) =>
            "Message expects a linked reply; acknowledgment alone did not satisfy it.",
    });
    format_attention_delivery(&mut v, is_dir, d.has_unread, caps);
    v
}

pub(super) fn reconcile_coordination(items: &mut [Value]) {
    for item in items {
        reconcile_item(item);
    }
}

fn reconcile_item(item: &mut Value) {
    const DESC: &str =
        "Take over your earlier session's active Triage for this verified conversation.";
    const EARLIER_REASON: &str = "Confirm this is the same verified conversation continuing its earlier session's Triage before calling triage_orchestrate action=takeover; no authority moves without explicit takeover.";
    const SUP_REASON: &str = "A newer live session of this verified conversation exists; take over the Triage from that newer session instead of resuming here.";
    if item["held_by_earlier_session"] == true {
        if item["action_template"]["tool"] != "triage_orchestrate" {
            item["takeover_command"] = Value::Null;
            return;
        }
        let args = item["takeover_command"]["arguments"].clone();
        item["action_template"]["arguments"] = args.clone();
        item["action_template"]["description"] = json!(DESC);
        item["next_action"] =
            json!({"tool": "triage_orchestrate", "kind": "command", "arguments": args});
        item["judgment_needed"]["reason"] = json!(EARLIER_REASON);
    } else if item["superseded_by_newer_session"] == true {
        item["action_template"] = Value::Null;
        item["next_action"] = item["next_read"].clone();
        item["judgment_needed"]["reason"] = json!(SUP_REASON);
    }
}
