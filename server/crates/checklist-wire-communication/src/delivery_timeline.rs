//! Bounded per-recipient delivery route history and readable timeline projection (CL-440).

mod sanitize;
pub use sanitize::{sanitize_codex_receipt, sanitize_route_receipt};

use serde_json::{Map, Value, json};

const MAX_ROUTE_RECEIPTS: usize = 50;

/// Append a route attempt receipt to a bounded JSON array without duplicating an identical attempt.
/// Returns `(updated_array, appended)`.
pub fn append_route_receipt(
    existing: Option<&Value>,
    legacy_latest: Option<&Value>,
    receipt: &Value,
    recorded_at: &str,
) -> (Value, bool) {
    let mut entries = seed_entries(existing, legacy_latest);
    let candidate = with_timestamp(receipt, recorded_at);
    let key = receipt_identity(&candidate);
    if entries.iter().any(|entry| receipt_identity(entry) == key) {
        return (Value::Array(entries), false);
    }
    entries.push(candidate);
    if entries.len() > MAX_ROUTE_RECEIPTS {
        let drop_count = entries.len() - MAX_ROUTE_RECEIPTS;
        // Keep the first recorded attempt and the latest tail so initial failures remain visible.
        if entries.len() > 2 {
            entries.drain(1..=drop_count);
        } else {
            entries.drain(0..drop_count);
        }
    }
    (Value::Array(entries), true)
}

fn seed_entries(existing: Option<&Value>, legacy_latest: Option<&Value>) -> Vec<Value> {
    if let Some(array) = existing.and_then(Value::as_array) {
        return array.clone();
    }
    match legacy_latest.filter(|v| v.is_object()) {
        Some(prev) => vec![prev.clone()],
        None => Vec::new(),
    }
}

fn with_timestamp(receipt: &Value, recorded_at: &str) -> Value {
    let mut out = receipt.clone();
    if let Some(obj) = out.as_object_mut()
        && !obj.contains_key("recorded_at")
        && !recorded_at.is_empty()
    {
        obj.insert("recorded_at".into(), json!(recorded_at));
    }
    out
}

/// Normalize a receipt for replay deduplication by ignoring wall-clock timestamps.
fn receipt_identity(receipt: &Value) -> Value {
    let Some(map) = receipt.as_object() else {
        return receipt.clone();
    };
    let mut normalized = Map::new();
    for (k, v) in map {
        if k != "recorded_at" && !v.is_null() {
            normalized.insert(k.clone(), v.clone());
        }
    }
    Value::Object(normalized)
}

/// Build an ordered human-readable delivery timeline for one recipient copy.
/// Transport attempts never prove receipt (`proves_receipt` is true only on explicit ack/addressed).
pub fn build_timeline(delivery: &Value, route_receipts: &[Value]) -> Vec<Value> {
    let role = delivery["recipient_role"].as_str();
    let mut events = Vec::new();
    events.push(timeline_event(EventFields {
        stage: "queued",
        status: "queued",
        occurred_at: delivery.get("created_at"),
        recipient_role: role,
        route: None,
        reason: None,
        summary: format!("Queued for {} pickup.", role.unwrap_or("recipient")),
        proves_receipt: false,
    }));
    for receipt in route_receipts {
        events.push(route_timeline_event(receipt, role));
    }
    if let Some(hook_state) = delivery["hook_state"].as_str() {
        events.push(timeline_event(EventFields {
            stage: "hook",
            status: hook_state,
            occurred_at: delivery.get("hook_written_at"),
            recipient_role: role,
            route: delivery["hook_route"].as_str(),
            reason: delivery["hook_reason"].as_str(),
            summary: format!("Hook transport state: {hook_state} (does not prove read)."),
            proves_receipt: false,
        }));
    }
    append_lifecycle_events(&mut events, delivery, role);
    events
}

fn append_lifecycle_events(events: &mut Vec<Value>, delivery: &Value, role: Option<&str>) {
    if delivery.get("fenced_at").is_some() || delivery["state"] == "fenced" {
        let reason = if delivery.get("native_closure_ref").is_some() {
            Some("native_session_closed")
        } else if delivery.get("owner_disconnect_ref").is_some() {
            Some("owner_disconnected")
        } else {
            Some("fenced")
        };
        events.push(timeline_event(EventFields {
            stage: "fenced",
            status: "fenced",
            occurred_at: delivery
                .get("fenced_at")
                .or_else(|| delivery.get("updated_at")),
            recipient_role: role,
            route: None,
            reason,
            summary: "Delivery fenced after session ended or disconnected; does not prove read."
                .into(),
            proves_receipt: false,
        }));
    }
    if let Some(ack_at) = delivery.get("acknowledged_at").filter(|v| !v.is_null()) {
        events.push(timeline_event(EventFields {
            stage: "acknowledged",
            status: "acknowledged",
            occurred_at: Some(ack_at),
            recipient_role: role,
            route: None,
            reason: delivery["reaction"].as_str(),
            summary: format!(
                "Explicitly acknowledged by {}.",
                role.unwrap_or("recipient")
            ),
            proves_receipt: true,
        }));
    }
    if let Some(addressed_at) = delivery.get("addressed_at").filter(|v| !v.is_null()) {
        events.push(timeline_event(EventFields {
            stage: "addressed",
            status: "addressed",
            occurred_at: Some(addressed_at),
            recipient_role: role,
            route: None,
            reason: delivery["disposition_id"].as_str(),
            summary: format!("Marked addressed by {}.", role.unwrap_or("recipient")),
            proves_receipt: true,
        }));
    }
}

fn route_timeline_event(receipt: &Value, role: Option<&str>) -> Value {
    let route = receipt["route"].as_str().unwrap_or("native_route");
    let status = receipt["result"].as_str().unwrap_or("observed");
    let reason = receipt["reason"]
        .as_str()
        .or_else(|| receipt["reason_code"].as_str())
        .or_else(|| receipt["observation"].as_str());
    let summary = match reason {
        Some(code) => format!("Native route {route}: {status} ({code}); pickup remains separate."),
        None => format!("Native route {route}: {status}; pickup remains separate."),
    };
    timeline_event(EventFields {
        stage: "route_attempt",
        status,
        occurred_at: receipt.get("recorded_at"),
        recipient_role: role,
        route: Some(route),
        reason,
        summary,
        proves_receipt: false,
    })
}

struct EventFields<'a> {
    stage: &'a str,
    status: &'a str,
    occurred_at: Option<&'a Value>,
    recipient_role: Option<&'a str>,
    route: Option<&'a str>,
    reason: Option<&'a str>,
    summary: String,
    proves_receipt: bool,
}

fn timeline_event(fields: EventFields<'_>) -> Value {
    let mut map = Map::new();
    map.insert("stage".into(), json!(fields.stage));
    map.insert("status".into(), json!(fields.status));
    if let Some(ts) = fields.occurred_at.filter(|v| !v.is_null()) {
        map.insert("occurred_at".into(), ts.clone());
    }
    if let Some(role) = fields.recipient_role {
        map.insert("recipient_role".into(), json!(role));
    }
    if let Some(route) = fields.route {
        map.insert("route".into(), json!(route));
    }
    if let Some(reason) = fields.reason {
        map.insert("reason".into(), json!(reason));
    }
    map.insert("summary".into(), json!(fields.summary));
    map.insert("proves_receipt".into(), json!(fields.proves_receipt));
    Value::Object(map)
}

/// Timeline for a saved note that produced zero delivery copies at send time.
pub fn zero_copy_timeline(pickup_pending: bool, created_at: &Value) -> Vec<Value> {
    let (stage, summary) = if pickup_pending {
        (
            "saved_for_pickup",
            "Saved for future pickup; no active recipient at send time.",
        )
    } else {
        (
            "history_only",
            "Saved in history only; no recipient delivery copy created.",
        )
    };
    vec![timeline_event(EventFields {
        stage,
        status: stage,
        occurred_at: Some(created_at),
        recipient_role: None,
        route: None,
        reason: None,
        summary: summary.into(),
        proves_receipt: false,
    })]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appends_distinct_attempts_and_deduplicates_replays() {
        let refused =
            json!({"route": "t3_thread_send", "result": "refused", "reason": "thread_missing"});
        let relayed = json!({"route": "t3_thread_send", "result": "relayed"});
        let (list, added1) = append_route_receipt(None, None, &refused, "2026-12-17T01:00:00Z");
        assert!(added1);
        assert_eq!(list.as_array().unwrap().len(), 1);
        let (list2, added2) =
            append_route_receipt(Some(&list), None, &refused, "2026-12-17T01:01:00Z");
        assert!(!added2);
        assert_eq!(list2.as_array().unwrap().len(), 1);
        let (list3, added3) =
            append_route_receipt(Some(&list2), None, &relayed, "2026-12-17T01:02:00Z");
        assert!(added3);
        assert_eq!(list3.as_array().unwrap().len(), 2);
        assert_eq!(list3[0]["result"], "refused");
        assert_eq!(list3[1]["result"], "relayed");
    }

    #[test]
    fn timeline_separates_transport_and_fencing_from_explicit_acknowledgment() {
        let receipts = vec![
            sanitize_route_receipt(&json!({
                "route": "t3_thread_send", "result": "refused",
                "reason": "thread_missing", "recorded_at": "2026-12-17T01:01:00Z"
            }))
            .unwrap(),
            sanitize_route_receipt(&json!({
                "route": "t3_thread_send", "result": "relayed",
                "recorded_at": "2026-12-17T01:02:00Z"
            }))
            .unwrap(),
        ];
        let delivery = json!({
            "recipient_role": "handler",
            "state": "acknowledged",
            "created_at": "2026-12-17T01:00:00Z",
            "acknowledged_at": "2026-12-17T01:05:00Z"
        });
        let timeline = build_timeline(&delivery, &receipts);
        assert_eq!(timeline.len(), 4);
        assert_eq!(timeline[0]["stage"], "queued");
        assert_eq!(timeline[0]["proves_receipt"], false);
        assert_eq!(timeline[1]["status"], "refused");
        assert_eq!(timeline[1]["proves_receipt"], false);
        assert_eq!(timeline[2]["status"], "relayed");
        assert_eq!(timeline[2]["proves_receipt"], false);
        assert_eq!(timeline[3]["stage"], "acknowledged");
        assert_eq!(timeline[3]["proves_receipt"], true);
    }

    #[test]
    fn zero_copy_timeline_marks_saved_for_pickup_and_history_only() {
        let ts = json!("2026-12-17T02:00:00Z");
        let pickup = zero_copy_timeline(true, &ts);
        assert_eq!(pickup[0]["stage"], "saved_for_pickup");
        assert_eq!(pickup[0]["proves_receipt"], false);
        let history = zero_copy_timeline(false, &ts);
        assert_eq!(history[0]["stage"], "history_only");
    }
}
