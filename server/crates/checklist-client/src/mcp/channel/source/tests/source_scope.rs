use super::*;

#[tokio::test]
async fn foreign_attempt_scope_refuses_before_admission_or_upload() {
    for (field, foreign) in [
        ("workspace_id", "sibling-workspace"),
        ("project_id", "other-project"),
        ("workspace_project_id", "primary-project"),
    ] {
        assert_refusal(field, foreign).await;
    }
}

async fn assert_refusal(field: &str, foreign: &str) {
    let Reply::Json(status, mut ticket) = capture_ticket(ATTEMPT) else {
        unreachable!();
    };
    ticket["data"]["source_attempt"][field] = json!(foreign);
    let (session, requests) = scripted_server(vec![Reply::Json(status, ticket)]).await;
    let (reply, announced) = exchange(&mut Mcp::new(session), None, Duration::from_secs(2)).await;
    assert_eq!(
        structured(&reply)["error"]["code"],
        "SOURCE_ATTESTATION_REFUSED"
    );
    assert!(announced.is_none());
    let requests = requests.await.unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].path,
        "/v1/projects/project/tickets/task?source_attempt=true"
    );
}
