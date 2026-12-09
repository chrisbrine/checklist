use super::*;

#[test]
fn legacy_hints_keep_the_inactive_wire_format() {
    let value = json!({"recipient_session_id": Uuid::new_v4(), "message_id": Uuid::new_v4()});
    let hint = parse(&value.to_string()).unwrap();
    assert!(hint.wake.is_none());
    assert_eq!(hint.inactive_body(), value);
}

#[test]
fn wake_metadata_accepts_only_pointer_fields() {
    let mut value = json!({
        "recipient_session_id": Uuid::new_v4(),
        "message_id": Uuid::new_v4(),
        "wake": {
            "delivery_id": Uuid::new_v4(),
            "recipient_generation": 1,
            "created_at": "2026-12-08T00:00:00Z",
            "ticket_key": "CL-42",
        }
    });
    assert!(parse(&value.to_string()).unwrap().wake.is_some());
    value["wake"]["body"] = json!("private note");
    assert!(parse(&value.to_string()).is_err());
}
