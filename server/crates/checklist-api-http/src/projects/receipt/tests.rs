//! CL-622: the project and ticket command routes explain RECEIPT_UNAVAILABLE.
use super::*;
use axum::response::IntoResponse;
use checklist_store_admission::OperationState;
use serde_json::Value;

const ID: &str = "00000000-0000-4000-8000-000000000001";

fn busy(_: &Extensions, _: &Value) -> Response {
    StatusCode::TOO_MANY_REQUESTS.into_response()
}

fn unencodable(_: &Extensions, _: &Value) -> Response {
    StatusCode::BAD_REQUEST.into_response()
}

async fn details(response: Response) -> Value {
    crate::base::receipt_tests::refusal_details(response, ID).await
}

fn succeeded() -> Receipt {
    Receipt {
        command_id: ID.into(),
        outcome: ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(
            json!({"id":"T-1"}),
        ))),
    }
}

#[tokio::test]
async fn a_refused_projection_names_the_kind_read_and_a_truthful_retry_flag() {
    let ext = Extensions::new();
    let reply = Reply {
        project: busy,
        ext: &ext,
        kind: ReceiptKind::of_method("task_edit"),
    };
    let response = project_receipt(&reply, succeeded(), true).expect("refusal");
    let busy = details(response).await;
    assert_eq!(busy["reason"], "output_busy");
    assert_eq!(busy["retryable"], true);
    let step = busy["next_step"].as_str().unwrap();
    assert!(
        step.contains("task_context") && !step.contains("batch_get"),
        "{step}"
    );

    let reply = Reply {
        project: unencodable,
        ext: &ext,
        kind: ReceiptKind::of_method("tag_create"),
    };
    let response = project_receipt(&reply, succeeded(), true).expect("refusal");
    let permanent = details(response).await;
    assert_eq!(permanent["reason"], "projection_failed");
    assert_eq!(permanent["retryable"], false);
    assert!(
        permanent["next_step"]
            .as_str()
            .unwrap()
            .contains("taxonomy_get")
    );
}

#[tokio::test]
async fn a_refused_operation_projection_is_explained() {
    let ext = Extensions::new();
    let reply = Reply {
        project: busy,
        ext: &ext,
        kind: ReceiptKind::Command,
    };
    let operation = Operation {
        id: uuid::Uuid::nil(),
        state: OperationState::Running,
        revision: 1,
        recoverable: false,
        outcome_unknown: false,
    };
    let receipt = Receipt {
        command_id: ID.into(),
        outcome: ReceiptOutcome::Operation(operation),
    };
    let response = project_receipt(&reply, receipt, false).expect("refusal");
    assert_eq!(details(response).await["retryable"], true);
}

#[tokio::test]
async fn a_store_receipt_failure_is_explained_on_the_project_route() {
    let ext = Extensions::new();
    let reply = Reply {
        project: busy,
        ext: &ext,
        kind: ReceiptKind::of_method("epic_create"),
    };
    let revoked = Error::receipt_unavailable(ID, Error::Unauthorized);
    let refused = details(super::super::reject_auth(&reply, revoked.into(), None)).await;
    assert_eq!(refused["reason"], "authority_changed");
    assert_eq!(refused["retryable"], false);
    assert!(refused["next_step"].as_str().unwrap().contains("epic_list"));
    let fenced = Error::receipt_unavailable(ID, Error::Fenced);
    let refused = details(super::super::reject_auth(&reply, fenced.into(), None)).await;
    assert_eq!(refused["reason"], "store_refused");
    assert_eq!(refused["retryable"], false);
}
