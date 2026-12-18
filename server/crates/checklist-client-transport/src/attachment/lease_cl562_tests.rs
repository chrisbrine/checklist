use super::*;

fn sample_lease(size: u64, offset: u64, length: u64) -> (Lease, Value) {
    let raw = json!({
        "id": "att-1", "project_id": "proj-1", "representation": "original",
        "object_id": Uuid::new_v4(), "object_version": 2,
        "size": size, "offset": offset, "length": length, "sha256": Digest::hash(b"")
    });
    let call = Download {
        project: "proj-1".into(), attachment: "att-1".into(),
        representation: "original".into(), version: Some(2), whole: false,
    };
    (Lease::parse(&raw, &call).unwrap(), raw)
}

#[test]
fn check_transfer_available_refuses_zero_byte_with_selector_and_next_step() {
    let (lease, mut raw) = sample_lease(0, 0, 0);
    assert!(lease.check_transfer_available(&raw).is_ok());
    raw["transfer_unavailable"] = json!({"reason": "object_changed"});
    let d = lease.check_transfer_available(&raw).unwrap_err().details;
    assert_eq!((&d["reason"], &d["affected_selector"]["attachment_id"], &d["affected_selector"]["object_version"]), (&json!("object_changed"), &json!("att-1"), &json!(2)));
    assert_eq!((&d["next_step"]["tool"], &d["next_step"]["arguments"]["representation"]), (&json!("attachment_read"), &json!("metadata")));
}

#[test]
fn lease_refusal_details_preserves_server_details_selector_and_next_step() {
    let (lease, _) = sample_lease(10, 0, 10);
    let cleaned = json!({"command_id": "cmd-1", "error": {"code": "ORIGINAL_CLEANED", "details": {"availability": "cleaned", "affected_selector": {"attachment_id": "att-1", "representation": "original", "expected_revision": 4}}}});
    let d = lease_refusal_details(&cleaned, &lease, 0, 10);
    assert_eq!((&d["server_error"], &d["server_details"]["availability"], &d["affected_selector"]["expected_revision"]), (&json!("ORIGINAL_CLEANED"), &json!("cleaned"), &json!(4)));
    assert_eq!((&d["next_step"]["tool"], &d["next_step"]["arguments"]["representation"]), (&json!("attachment_read"), &json!("metadata")));
    let forbidden = lease_refusal_details(&json!({"command_id": "cmd-2", "error": {"code": "FORBIDDEN", "details": {}}}), &lease, 0, 10);
    assert_eq!(forbidden["next_step"]["tool"], "project_list");
}
