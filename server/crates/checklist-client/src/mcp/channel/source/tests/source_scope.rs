use super::*;

#[tokio::test]
async fn foreign_attempt_scope_refuses_before_admission_or_upload() {
    for (patches, reason) in [
        (vec![("id", "other-attempt")], "attempt_id_mismatch"),
        (vec![("project_id", "other-project")], "project_mismatch"),
        (
            vec![
                ("workspace_id", "foreign-workspace"),
                ("workspace_project_id", "primary-project"),
            ],
            "workspace_project_mismatch",
        ),
        (
            vec![("workspace_id", "sibling-workspace")],
            "workspace_mismatch",
        ),
        (vec![], "attempt_not_eligible"),
    ] {
        assert_refusal(&patches, reason).await;
    }
}

#[tokio::test]
async fn absent_source_attempt_allows_older_server_before_wave_five() {
    let Reply::Json(status, mut legacy) = capture_ticket(ATTEMPT) else {
        unreachable!();
    };
    legacy["data"]
        .as_object_mut()
        .unwrap()
        .remove("source_attempt");
    let registration = Uuid::new_v4();
    let (session, requests) = scripted_server(vec![
        Reply::Json(status, legacy),
        admission(registration, REGISTRATION_PROOF),
    ])
    .await;
    let (reply, announced) = exchange(&mut Mcp::new(session), None, Duration::from_secs(2)).await;
    assert_eq!(announced, Some(registration));
    assert_ne!(
        structured(&reply)["error"]["code"],
        "SOURCE_ATTESTATION_REFUSED"
    );
    assert!(requests.await.unwrap().len() >= 2);
}

async fn assert_refusal(patches: &[(&str, &str)], reason: &str) {
    let Reply::Json(status, mut ticket) = capture_ticket(ATTEMPT) else {
        unreachable!();
    };
    if patches.is_empty() {
        ticket["data"]["source_attempt"] = Value::Null;
    } else {
        for (field, foreign) in patches {
            ticket["data"]["source_attempt"][field] = json!(foreign);
        }
    }
    let (session, requests) = scripted_server(vec![Reply::Json(status, ticket)]).await;
    let (reply, announced) = exchange(&mut Mcp::new(session), None, Duration::from_secs(2)).await;
    let error = &structured(&reply)["error"];
    assert_eq!(error["code"], "SOURCE_ATTESTATION_REFUSED");
    assert_eq!(error["details"]["reason"], reason);
    assert!(error["details"].get("attempt_workspace_id").is_none());
    assert!(announced.is_none());
    let requests = requests.await.unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].path,
        "/v1/projects/project/tickets/task?source_attempt=true"
    );
}
