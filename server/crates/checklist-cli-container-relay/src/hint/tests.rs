use super::*;

/// Mirror of the pre-CL-711 deployed container host structs with `deny_unknown_fields`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyDeliveryHint {
    recipient_session_id: Uuid,
    message_id: Uuid,
    #[serde(default)]
    wake: Option<LegacyWake>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyWake {
    delivery_id: Uuid,
    recipient_generation: i64,
    created_at: String,
    ticket_key: Option<String>,
}

#[test]
fn legacy_hints_keep_the_inactive_wire_format() {
    let value = json!({"recipient_session_id": Uuid::new_v4(), "message_id": Uuid::new_v4()});
    let hint = parse(&value.to_string()).unwrap();
    assert!(hint.wake.is_none());
    assert_eq!(hint.inactive_body(), value);
    let legacy: LegacyDeliveryHint = serde_json::from_value(value).unwrap();
    assert!(legacy.wake.is_none());
}

#[test]
fn parses_legacy_pointer_wake_and_preserves_old_host_compatibility() {
    let value = json!({
        "recipient_session_id": Uuid::new_v4(),
        "message_id": Uuid::new_v4(),
        "wake": {
            "delivery_id": Uuid::new_v4(),
            "recipient_generation": 1,
            "created_at": "2026-12-16T00:00:00Z",
            "ticket_key": "CL-42",
        }
    });
    let legacy: LegacyDeliveryHint = serde_json::from_value(value.clone()).unwrap();
    let legacy_wake = legacy.wake.unwrap();
    assert!(!legacy.recipient_session_id.is_nil() && !legacy.message_id.is_nil());
    assert!(!legacy_wake.delivery_id.is_nil());
    assert_eq!(legacy_wake.recipient_generation, 1);
    assert_eq!(legacy_wake.created_at, "2026-12-16T00:00:00Z");
    assert_eq!(legacy_wake.ticket_key.as_deref(), Some("CL-42"));

    let hint = parse(&value.to_string()).unwrap();
    let wake = hint.wake.unwrap();
    assert_eq!(wake.ticket_key.as_deref(), Some("CL-42"));
    assert!(wake.context.is_none());
}

#[test]
fn parses_wake_with_context_and_tolerates_future_fields() {
    let value = json!({
        "recipient_session_id": Uuid::new_v4(),
        "message_id": Uuid::new_v4(),
        "future_top_level": "ignored",
        "wake": {
            "delivery_id": Uuid::new_v4(),
            "recipient_generation": 2,
            "created_at": "2026-12-16T12:00:00Z",
            "ticket_key": "CL-711",
            "future_wake_field": 99,
            "context": {
                "project_name": "Checklist",
                "subject_kind": "ticket",
                "subject_key": "CL-711",
                "subject_title": "Include note context",
                "notice_kind": "owner_direction",
                "origin": "human_ui",
                "author_display": "Owner",
                "recipient_role": "handler",
                "recipient_label": "Also sent to Claude, which orchestrates Pass 30.",
                "body_excerpt": "Include context in wakes.",
                "body_truncated": false,
                "future_context_field": true
            }
        }
    });
    assert!(serde_json::from_value::<LegacyDeliveryHint>(value.clone()).is_err());
    let hint = parse(&value.to_string()).unwrap();
    let ctx = hint.wake.unwrap().context.unwrap();
    assert_eq!(ctx.project_name.as_deref(), Some("Checklist"));
    assert_eq!(ctx.subject_key.as_deref(), Some("CL-711"));
    assert_eq!(ctx.notice_kind.as_deref(), Some("owner_direction"));
    assert_eq!(ctx.origin.as_deref(), Some("human_ui"));
    assert_eq!(
        ctx.body_excerpt.as_deref(),
        Some("Include context in wakes.")
    );
    assert!(!ctx.body_truncated);
}
