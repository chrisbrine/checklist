use super::*;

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
        (ReceiptFault::ReadFailed, "receipt_read_failed", true),
        (ReceiptFault::AuthorityChanged, "authority_changed", false),
        (ReceiptFault::Unreadable, "receipt_unreadable", false),
    ];
    for (fault, reason, retryable) in cases {
        let refusal = explained_receipt("id", fault);
        assert_eq!(refusal["command_id"], "id");
        assert_eq!(refusal["error"]["code"], "RECEIPT_UNAVAILABLE");
        let details = &refusal["error"]["details"];
        assert_eq!(details["reason"], reason);
        assert_eq!(details["retryable"], retryable);
        assert!(details["next_step"].as_str().is_some_and(|s| !s.is_empty()));
    }
    assert_eq!(
        ReceiptFault::from_status(StatusCode::PAYLOAD_TOO_LARGE),
        ReceiptFault::TooLarge
    );
    for status in [
        StatusCode::TOO_MANY_REQUESTS,
        StatusCode::SERVICE_UNAVAILABLE,
    ] {
        assert_eq!(ReceiptFault::from_status(status), ReceiptFault::Busy);
    }
}
