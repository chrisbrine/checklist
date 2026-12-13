use super::*;
use axum::http::StatusCode;

fn member(n: usize, note: usize) -> Value {
    json!({"id":format!("review-{n}"),"task_id":format!("task-{n}"),"key":format!("CL-{n}"),
        "verdict":"pass","revision":3,"completion":{"completed":true},
        "review_assessment":{"contract":{"text":"c".repeat(note)},"rationale":"r".repeat(note)},
        "review_requirement_snapshot":{"text":"s".repeat(note)}})
}

fn batch(members: usize, note: usize) -> Value {
    let results: Vec<_> = (0..members).map(|n| member(n, note)).collect();
    json!({"command_id":"c","command_outcome":"succeeded","operation_id":"o",
        "data":{"batch_id":"b","phase_completed":"review","results":results}})
}

#[test]
fn small_batch_receipt_is_unchanged() {
    let original = batch(2, 10);
    let mut bounded = original.clone();
    assert!(is_batch_receipt(&bounded));
    assert!(bound_batch_receipt(&mut bounded, BATCH_RECEIPT_BYTES));
    assert_eq!(bounded, original);
}

#[test]
fn large_batch_receipt_keeps_every_member_outcome_within_budget() {
    let mut value = batch(200, 64 * KIB);
    assert!(encoded_len(&value) > 16 * crate::limits::MIB);
    assert!(bound_batch_receipt(&mut value, BATCH_RECEIPT_BYTES));
    assert!(value.to_string().len() <= BATCH_RECEIPT_BYTES);
    // Three copies (data, quoted text and envelope) fit one ordinary projection.
    assert!(3 * value.to_string().len() < ORDINARY_OUTPUT_BYTES);
    let results = value["data"]["results"].as_array().unwrap();
    assert_eq!(results.len(), 200);
    results.iter().enumerate().for_each(assert_member_kept);
    let marker = &value["data"]["result_bounded"];
    assert_eq!(marker["reason"], "result_too_large");
    assert_eq!(marker["budget_bytes"], BATCH_RECEIPT_BYTES);
    assert_eq!(marker["read_with"], batch_read_with());
    assert_eq!(value["command_outcome"], "succeeded");
}

fn assert_member_kept((n, row): (usize, &Value)) {
    assert_eq!(row["task_id"], format!("task-{n}"));
    assert_eq!(row["verdict"], "pass");
    assert_eq!(row["completion"], json!({"completed":true}));
    assert_eq!(
        row["omitted_fields"],
        json!(["review_assessment", "review_requirement_snapshot"])
    );
    assert!(row.get("review_assessment").is_none());
}

#[test]
fn batch_receipt_that_cannot_fit_reports_it() {
    let mut value = batch(4, 1);
    assert!(!bound_batch_receipt(&mut value, 64));
    let mut other = json!({"data":{"batch_id":"b","results":"x".repeat(200)}});
    assert!(!bound_batch_receipt(&mut other, 64));
}

#[test]
fn every_receipt_refusal_explains_its_reason() {
    let cases = [
        (ReceiptFault::TooLarge, "result_too_large", false),
        (ReceiptFault::Busy, "output_busy", true),
        (ReceiptFault::ProjectionFailed, "projection_failed", false),
        (ReceiptFault::ReadFailed, "receipt_read_failed", true),
        (ReceiptFault::StoreRefused, "store_refused", false),
        (ReceiptFault::AuthorityChanged, "authority_changed", false),
        (ReceiptFault::Unreadable, "receipt_unreadable", false),
    ];
    for (fault, reason, retryable) in cases {
        let refusal = explained_receipt("id", fault, ReceiptKind::Command);
        assert_eq!(refusal["command_id"], "id");
        assert_eq!(refusal["error"]["code"], "RECEIPT_UNAVAILABLE");
        let details = &refusal["error"]["details"];
        assert_eq!(details["reason"], reason);
        assert_eq!(details["retryable"], retryable);
        assert_eq!(fault.retryable(), retryable);
        assert!(details["next_step"].as_str().is_some_and(|s| !s.is_empty()));
        assert_eq!(details.as_object().unwrap().len(), 3);
    }
}

#[test]
fn only_temporary_projection_statuses_are_retryable() {
    assert_eq!(
        ReceiptFault::from_status(StatusCode::PAYLOAD_TOO_LARGE),
        ReceiptFault::TooLarge
    );
    for status in [
        StatusCode::TOO_MANY_REQUESTS,
        StatusCode::REQUEST_TIMEOUT,
        StatusCode::SERVICE_UNAVAILABLE,
        StatusCode::GATEWAY_TIMEOUT,
    ] {
        assert_eq!(ReceiptFault::from_status(status), ReceiptFault::Busy);
        assert!(ReceiptFault::from_status(status).retryable(), "{status}");
    }
    // An encoding failure (400, 415) or a missing frame budget (500) repeats.
    for status in [
        StatusCode::BAD_REQUEST,
        StatusCode::UNSUPPORTED_MEDIA_TYPE,
        StatusCode::INTERNAL_SERVER_ERROR,
        StatusCode::CONFLICT,
    ] {
        let fault = ReceiptFault::from_status(status);
        assert_eq!(fault, ReceiptFault::ProjectionFailed, "{status}");
        let details = receipt_details(fault, ReceiptKind::Ticket);
        assert_eq!(details["retryable"], false, "{status}");
    }
}

#[test]
fn a_permanent_store_cause_is_not_retryable() {
    let temporary = [
        ("STORE_UNAVAILABLE", None),
        ("STORE_UNAVAILABLE", Some("40001")),
        ("STORE_UNAVAILABLE", Some("40P01")),
        ("STORE_UNAVAILABLE", Some("55P03")),
        ("STORE_UNAVAILABLE", Some("57014")),
        ("STORE_UNAVAILABLE", Some("08006")),
        ("STORE_UNAVAILABLE", Some("53300")),
        ("LEASE_LOST", None),
        ("OBJECT_WORK_BUSY", None),
    ];
    for (code, state) in temporary {
        let fault = ReceiptFault::from_cause(code, state);
        assert_eq!(fault, ReceiptFault::ReadFailed, "{code} {state:?}");
        assert!(fault.retryable());
    }
    let permanent = [
        (
            "STORE_UNAVAILABLE",
            Some("23505"),
            ReceiptFault::StoreRefused,
        ),
        (
            "STORE_UNAVAILABLE",
            Some("42P01"),
            ReceiptFault::StoreRefused,
        ),
        ("STORE_FENCED", None, ReceiptFault::StoreRefused),
        (
            "STORE_CONTINUITY_UNPROVED",
            None,
            ReceiptFault::StoreRefused,
        ),
        ("FORBIDDEN", None, ReceiptFault::AuthorityChanged),
        ("OWNER_PROOF_REFUSED", None, ReceiptFault::AuthorityChanged),
        ("NOT_FOUND", None, ReceiptFault::Unreadable),
        ("CONFLICT", None, ReceiptFault::Unreadable),
        ("INVALID_INPUT", None, ReceiptFault::Unreadable),
    ];
    for (code, state, expected) in permanent {
        let fault = ReceiptFault::from_cause(code, state);
        assert_eq!(fault, expected, "{code} {state:?}");
        let refusal = explained_receipt("id", fault, ReceiptKind::Project);
        assert_eq!(refusal["error"]["details"]["retryable"], false, "{code}");
        let step = refusal["error"]["details"]["next_step"].as_str().unwrap();
        assert!(step.contains("taxonomy_get"), "{code}: {step}");
    }
}

#[test]
fn next_step_names_the_read_for_the_receipt_kind() {
    let cases = [
        ("batch_review_record", ReceiptKind::Batch, "batch_get"),
        ("task_bulk_edit", ReceiptKind::Ticket, "task_context"),
        ("work_submit", ReceiptKind::Ticket, "task_context"),
        ("human_request_create", ReceiptKind::Ticket, "task_context"),
        ("tag_create", ReceiptKind::Project, "taxonomy_get"),
        ("triage_orchestrate", ReceiptKind::Project, "triage_list"),
        ("media_type_create", ReceiptKind::Media, "media_type_get"),
        (
            "attachment_read",
            ReceiptKind::Attachment,
            "attachment_list",
        ),
        (
            "storage_missing_settle",
            ReceiptKind::Attachment,
            "attachment_list",
        ),
        (
            "project_icon_import",
            ReceiptKind::Attachment,
            "project_list",
        ),
        (
            "project_settings_save",
            ReceiptKind::Settings,
            "project_settings_get",
        ),
        ("session_update", ReceiptKind::Identity, "session_list"),
        ("message_send", ReceiptKind::Command, "own read"),
    ];
    for (method, kind, read) in cases {
        assert_eq!(ReceiptKind::of_method(method), kind, "{method}");
        for fault in [
            ReceiptFault::TooLarge,
            ReceiptFault::Busy,
            ReceiptFault::Unreadable,
        ] {
            let details = receipt_details(fault, kind);
            let step = details["next_step"].as_str().unwrap();
            assert!(step.contains(read), "{method} {fault:?}: {step}");
            let batch = kind == ReceiptKind::Batch;
            assert_eq!(step.contains("batch_get"), batch, "{method}: {step}");
        }
    }
    let ticket = json!({"data":{"kind":"task_bulk_edit","rows":[]}});
    assert_eq!(ReceiptKind::of_receipt(&batch(1, 1)), ReceiptKind::Batch);
    assert_eq!(ReceiptKind::of_receipt(&ticket), ReceiptKind::Ticket);
    let other = json!({"data":{"id":"t"}});
    assert_eq!(ReceiptKind::of_receipt(&other), ReceiptKind::Command);
}

#[test]
fn explanation_keeps_other_refusal_details() {
    let mut details = json!({"replayable":true,"receipt_stored":true,"cause":"OBJECT_WORK_BUSY",
        "read_hold_id":"hold"});
    explain_details(
        &mut details,
        ReceiptFault::ReadFailed,
        ReceiptKind::Attachment,
    );
    assert_eq!(details["replayable"], true);
    assert_eq!(details["read_hold_id"], "hold");
    assert_eq!(details["reason"], "receipt_read_failed");
    assert_eq!(details["retryable"], true);
    let mut empty = Value::Null;
    explain_details(&mut empty, ReceiptFault::Unreadable, ReceiptKind::Ticket);
    assert_eq!(
        empty,
        receipt_details(ReceiptFault::Unreadable, ReceiptKind::Ticket)
    );
    let refusal = receipt_refusal("id", details.clone());
    assert_eq!(refusal["error"]["details"], details);
}
