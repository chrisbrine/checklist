//! CL-622: the shared HTTP receipt refusal used by the media, project and
//! owner settings routes.
use super::*;
use checklist_store_core::{AuthError, Error};

/// The details of a bounded `RECEIPT_UNAVAILABLE` refusal for command `id`.
pub(crate) async fn refusal_details(response: axum::response::Response, id: &str) -> Value {
    assert_eq!(response.status(), axum::http::StatusCode::CONFLICT);
    let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024)
        .await
        .expect("bounded refusal");
    let reply: Value = serde_json::from_slice(&bytes).expect("JSON refusal");
    assert_eq!(reply["command_id"], id);
    assert_eq!(reply["error"]["code"], "RECEIPT_UNAVAILABLE");
    reply["error"]["details"].clone()
}

async fn details(response: axum::response::Response) -> Value {
    refusal_details(response, "command").await
}

#[tokio::test]
async fn a_media_receipt_failure_is_explained_with_the_media_read() {
    let lost = AuthError::from(Error::receipt_unavailable("command", Error::Database(None)));
    let refusal = auth_receipt_response(&lost, ReceiptKind::Media).expect("receipt refusal");
    let lost = details(refusal).await;
    assert_eq!(lost["reason"], "receipt_read_failed");
    assert_eq!(lost["retryable"], true);
    let step = lost["next_step"].as_str().unwrap();
    assert!(
        step.contains("media_round_get") && !step.contains("batch_get"),
        "{step}"
    );
    let gone = AuthError::from(Error::receipt_unavailable("command", Error::ResultExpired));
    let gone = details(auth_receipt_response(&gone, ReceiptKind::Media).unwrap()).await;
    assert_eq!(gone["reason"], "receipt_unreadable");
    assert_eq!(gone["retryable"], false);
}

#[test]
fn other_failures_are_not_receipt_refusals() {
    for error in [AuthError::Unauthenticated, Error::Unauthorized.into()] {
        assert!(auth_receipt_response(&error, ReceiptKind::Media).is_none());
    }
}

#[tokio::test]
async fn a_refused_projection_is_retryable_only_when_temporary() {
    use axum::http::StatusCode;
    let busy =
        projected_receipt_response("command", StatusCode::TOO_MANY_REQUESTS, ReceiptKind::Media);
    assert_eq!(details(busy).await["retryable"], true);
    let broken = projected_receipt_response("command", StatusCode::BAD_REQUEST, ReceiptKind::Media);
    assert_eq!(details(broken).await["retryable"], false);
}
