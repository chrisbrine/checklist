use super::*;
use checklist_store_core::Error as StoreError;

async fn body(response: Response) -> Value {
    let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024)
        .await
        .expect("bounded refusal");
    serde_json::from_slice(&bytes).expect("JSON refusal")
}

async fn refusal(failure: Failure) -> (StatusCode, Value) {
    let response = failure.receipt_response().expect("receipt refusal");
    (response.status(), body(response).await)
}

#[tokio::test]
async fn a_store_receipt_failure_is_explained_on_the_object_route() {
    let temporary = StoreError::receipt_unavailable("command", StoreError::Database(None));
    let (status, reply) = refusal(Failure::from(temporary)).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(reply["command_id"], "command");
    assert_eq!(reply["error"]["code"], "RECEIPT_UNAVAILABLE");
    let details = &reply["error"]["details"];
    assert_eq!(details["reason"], "receipt_read_failed");
    assert_eq!(details["retryable"], true);
    let step = details["next_step"].as_str().unwrap();
    assert!(
        step.contains("attachment_list") && !step.contains("batch_get"),
        "{step}"
    );

    let revoked = StoreError::receipt_unavailable("command", StoreError::Unauthorized);
    let (_, reply) = refusal(Failure::from(revoked)).await;
    assert_eq!(reply["error"]["details"]["reason"], "authority_changed");
    assert_eq!(reply["error"]["details"]["retryable"], false);
}

#[tokio::test]
async fn a_failed_live_projection_keeps_its_details_and_a_truthful_retry_flag() {
    // A stored receipt whose fresh transfer signature failed (CL-614 shape).
    let mut busy = Failure::new(StatusCode::SERVICE_UNAVAILABLE, "RECEIPT_UNAVAILABLE")
        .with_command("command".into(), "unknown");
    busy.details = json!({"replayable":true,"receipt_stored":true,"cause":"OBJECT_WORK_BUSY",
        "read_hold_id":"hold"});
    let (_, reply) = refusal(busy).await;
    let details = &reply["error"]["details"];
    assert_eq!(details["retryable"], details["replayable"]);
    assert_eq!(details["reason"], "receipt_read_failed");
    assert_eq!(details["read_hold_id"], "hold");
    assert_eq!(details["cause"], "OBJECT_WORK_BUSY");

    let permanent = Failure::new(StatusCode::PRECONDITION_FAILED, "RECEIPT_UNAVAILABLE")
        .with_command("command".into(), "succeeded");
    let (_, reply) = refusal(permanent).await;
    assert_eq!(reply["error"]["details"]["reason"], "projection_failed");
    assert_eq!(reply["error"]["details"]["retryable"], false);
}

#[test]
fn other_failures_are_unchanged() {
    let other = Failure::new(StatusCode::CONFLICT, "CONFLICT").with_command("c".into(), "rejected");
    let other = other.receipt_response().expect_err("not a receipt refusal");
    assert_eq!(other.details, json!({}));
    let unknown = Failure::new(StatusCode::CONFLICT, "RECEIPT_UNAVAILABLE");
    assert!(unknown.receipt_response().is_err());
}
