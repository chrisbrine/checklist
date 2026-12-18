use super::*;

fn sample_read() -> Read {
    Read {
        attachment_id: "att-1".into(),
        expected_revision: Some(3),
        representation: Representation::Original,
        object_version: Some(2),
        offset: Some(10),
        length: Some(64),
        stream_whole: false,
    }
}

#[test]
fn read_failures_attach_affected_selector_and_valid_next_step_without_preview_fallback() {
    let read = sample_read();
    let selector = ReadSelector::from_read(&read);

    let cleaned = Failure::from(Error::OriginalUnavailable("cleaned".into()))
        .with_read_context("proj-1", &selector);
    assert_eq!(cleaned.code, "ORIGINAL_CLEANED");
    assert_eq!(cleaned.details["availability"], "cleaned");
    assert_eq!(
        cleaned.details["affected_selector"],
        json!({
            "attachment_id": "att-1",
            "representation": "original",
            "object_version": 2,
            "expected_revision": 3,
            "offset": 10,
            "length": 64
        })
    );
    assert_eq!(cleaned.details["next_step"]["tool"], "attachment_read");
    assert_eq!(
        cleaned.details["next_step"]["arguments"],
        json!({"project_id": "proj-1", "attachment_id": "att-1", "representation": "metadata"})
    );

    let conflict = Failure::from(Error::Conflict).with_read_context("proj-1", &selector);
    assert_eq!(conflict.details["next_step"]["tool"], "attachment_read");
    assert_eq!(
        conflict.details["next_step"]["arguments"]["representation"],
        "metadata"
    );

    let missing = Failure::from(Error::Missing).with_read_context("proj-1", &selector);
    assert_eq!(missing.details["next_step"]["tool"], "attachment_list");
    assert_eq!(
        missing.details["next_step"]["arguments"],
        json!({"project_id": "proj-1"})
    );

    let forbidden = Failure::from(Error::Forbidden).with_read_context("proj-1", &selector);
    assert_eq!(forbidden.details["next_step"]["tool"], "project_list");

    let unauth =
        Failure::from(AuthError::Unauthenticated).with_read_context("proj-1", &selector);
    assert_eq!(unauth.details["next_step"]["tool"], "service_info");
}

#[test]
fn stored_receipt_projection_refusals_keep_exact_unprojected_details() {
    let read = sample_read();
    let selector = ReadSelector::from_read(&read);
    let mut stored = Failure::new(StatusCode::FORBIDDEN, "FORBIDDEN");
    stored.details = json!({
        "replayable": false,
        "receipt_stored": true,
        "cause": "FORBIDDEN",
        "read_hold_id": "hold-1"
    });
    let unchanged = stored.with_read_context("proj-1", &selector);
    assert_eq!(
        unchanged.details,
        json!({
            "replayable": false,
            "receipt_stored": true,
            "cause": "FORBIDDEN",
            "read_hold_id": "hold-1"
        })
    );
}

#[test]
fn transfer_unavailable_enriches_all_read_handle_reasons() {
    let lease: Lease = serde_json::from_value(json!({
        "attachment": {
            "id": "att-9", "project_id": "proj-1", "task_id": "CL-562", "revision": 4,
            "name": "report.txt", "mode": "managed", "availability": "available",
            "size": 100, "sha256": "abc", "keep_original": true, "unlinked": false
        },
        "representation": "original",
        "object_id": "00000000-0000-0000-0000-000000000001",
        "object_version": 2,
        "sha256": "abc",
        "size": 100,
        "offset": 16,
        "length": 32,
        "next_offset": 48,
        "eof": false,
        "read_hold_id": "hold-9",
        "read_hold_expires_at": "2030-01-01T00:00:00Z"
    }))
    .unwrap();

    for (reason, expected_tool, expected_rep) in [
        ("read_hold_closed", "attachment_read", Some("original")),
        ("read_hold_expiring", "attachment_read", Some("original")),
        ("object_changed", "attachment_read", Some("metadata")),
        ("object_removing", "attachment_read", Some("metadata")),
        ("attachment_link_changed", "attachment_read", Some("metadata")),
        ("ticket_unavailable", "task_list", None),
        ("empty_range", "attachment_read", Some("metadata")),
        ("range_changed", "attachment_read", Some("metadata")),
    ] {
        let details = transfer_unavailable_details("proj-1", &lease, reason);
        assert_eq!(details["reason"], reason);
        assert_eq!(
            details["affected_selector"],
            json!({
                "attachment_id": "att-9",
                "representation": "original",
                "object_version": 2,
                "offset": 16,
                "length": 32
            })
        );
        assert_eq!(details["next_step"]["tool"], expected_tool, "{reason}");
        if let Some(rep) = expected_rep {
            assert_eq!(
                details["next_step"]["arguments"]["representation"], rep,
                "{reason}"
            );
        }
    }
}
