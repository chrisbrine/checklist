//! CL-622: the owner settings route explains RECEIPT_UNAVAILABLE.
use super::*;
use axum::response::IntoResponse;

const ID: &str = "00000000-0000-4000-8000-000000000002";

fn timed_out(_: &Extensions, _: &Value) -> Response {
    StatusCode::REQUEST_TIMEOUT.into_response()
}

fn missing_budget(_: &Extensions, _: &Value) -> Response {
    StatusCode::INTERNAL_SERVER_ERROR.into_response()
}

async fn details(response: Response) -> Value {
    let details = crate::base::receipt_tests::refusal_details(response, ID).await;
    let step = details["next_step"].as_str().expect("next step");
    assert!(step.contains("project_settings_get") && !step.contains("batch_get"));
    details
}

fn saved() -> checklist_store_admission::Receipt {
    checklist_store_admission::Receipt {
        command_id: ID.into(),
        outcome: ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(
            json!({"revision":2}),
        ))),
    }
}

#[tokio::test]
async fn a_refused_settings_projection_is_explained() {
    let ext = Extensions::new();
    let response = save_receipt(timed_out, &ext, saved(), None).expect("refusal");
    let temporary = details(response).await;
    assert_eq!(temporary["reason"], "output_busy");
    assert_eq!(temporary["retryable"], true);
    let response = save_receipt(missing_budget, &ext, saved(), None).expect("refusal");
    let permanent = details(response).await;
    assert_eq!(permanent["reason"], "projection_failed");
    assert_eq!(permanent["retryable"], false);
}

#[tokio::test]
async fn a_store_receipt_failure_is_explained_on_the_settings_route() {
    let ext = Extensions::new();
    let revoked = Error::receipt_unavailable(ID, Error::OwnerProofRefused).into();
    let refused = details(auth_error(timed_out, &ext, revoked, None, true)).await;
    assert_eq!(refused["reason"], "authority_changed");
    assert_eq!(refused["retryable"], false);
    let missing = Error::receipt_unavailable(ID, Error::NotFound).into();
    let refused = details(auth_error(timed_out, &ext, missing, None, true)).await;
    assert_eq!(refused["reason"], "receipt_unreadable");
    assert_eq!(refused["retryable"], false);
}

#[test]
fn decode_save_args_rejects_duplicate_keys_at_all_depths() {
    let ok = br#"{"project_id":"proj-1","work_health_settings":{"enabled":true,"hours":4}}"#;
    assert!(decode_save_args(ok, true).is_ok());
    for dup in [
        br#"{"project_id":"proj-1","project_id":"proj-2"}"#.as_slice(),
        br#"{"project_id":"proj-1","work_health_settings":{"enabled":true,"enabled":false}}"#,
        br#"{"project_id":"proj-1","work_health_settings":{"nested":{"a":1,"\u0061":2}}}"#,
    ] {
        assert!(
            matches!(decode_save_args(dup, true), Err(Error::InvalidInput)),
            "{}",
            String::from_utf8_lossy(dup)
        );
    }
}
