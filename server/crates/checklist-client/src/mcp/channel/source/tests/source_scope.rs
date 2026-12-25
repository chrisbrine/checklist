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
    let data = structured(&reply);
    let error = &data["error"];
    assert_eq!(
        (
            error["code"].as_str(),
            error["details"]["reason"].as_str(),
            error["details"].get("attempt_workspace_id").is_none(),
            data["write_outcome"].as_str(),
            data["recovery"]["code"].as_str(),
            data["recovery"]["retry"]["retryable"].as_bool(),
            data["recovery"]["retry"]["intent_policy"].as_str(),
            data["recovery"]["next_action"]["tool"].as_str(),
            announced.is_none(),
        ),
        (
            Some("SOURCE_ATTESTATION_REFUSED"),
            Some(reason),
            true,
            Some("rejected_before_execution"),
            Some("SOURCE_ATTESTATION_REFUSED"),
            Some(false),
            Some("new_intent_after_change"),
            Some("project_resolve"),
            true,
        )
    );
    let requests = requests.await.unwrap();
    assert_eq!(
        (requests.len(), requests[0].path.as_str()),
        (1, "/v1/projects/project/tickets/task?source_attempt=true")
    );
}

#[tokio::test]
async fn source_capture_unknown_in_progress_and_outside_scope_carry_recovery() {
    let fixture = CaptureFixture::new();
    let (release, hold) = tokio::sync::oneshot::channel();
    let (session, requests) = scripted_server_with(|origin| {
        fixture
            .start(origin, Reply::CapturePut(hold, false))
            .into_iter()
            .chain([capture_ticket(ATTEMPT), capture_ticket(ATTEMPT)])
            .collect()
    })
    .await;
    let mut mcp = Mcp::new(session);
    let (accepted, _) = exchange(&mut mcp, None, Duration::from_millis(600)).await;
    let _ = accepted_id(&accepted);

    let (busy, announced) = exchange(&mut mcp, None, Duration::from_secs(2)).await;
    assert_busy_capture(&busy, announced);

    let unknown_id = Uuid::new_v4();
    let (unknown, _) = exchange(&mut mcp, Some(unknown_id), Duration::from_secs(2)).await;
    assert_unknown_capture(&unknown, unknown_id);

    let _ = release.send(());
    drop(mcp);
    let _ = requests.await;
}

fn assert_busy_capture(busy: &Value, announced: Option<Uuid>) {
    assert!(announced.is_none());
    let bdata = structured(busy);
    assert_eq!(
        (
            bdata["error"]["code"].as_str(),
            bdata["write_outcome"].as_str(),
            bdata["recovery"]["code"].as_str(),
            bdata["recovery"]["retry"]["retryable"].as_bool(),
            bdata["recovery"]["retry"]["intent_policy"].as_str(),
        ),
        (
            Some("SOURCE_CAPTURE_IN_PROGRESS"),
            Some("rejected_before_execution"),
            Some("SOURCE_CAPTURE_IN_PROGRESS"),
            Some(true),
            Some("new_intent_after_change"),
        )
    );
}

fn assert_unknown_capture(unknown: &Value, unknown_id: Uuid) {
    let udata = structured(unknown);
    assert_eq!(
        (
            udata["error"]["code"].as_str(),
            udata["write_outcome"].as_str(),
            udata["recovery"]["retry"]["intent_policy"].as_str(),
            udata["recovery"]["next_action"]["tool"].as_str(),
            &udata["recovery"]["next_action"]["arguments"],
        ),
        (
            Some("COMMAND_OUTCOME_UNKNOWN"),
            Some("unknown"),
            Some("reconcile_original_intent"),
            Some("command_status"),
            &json!({"command_id": unknown_id}),
        )
    );
}

#[test]
fn outside_scope_source_failure_carries_recovery() {
    let outside = failure_reply(json!(9), refusal("SOURCE_PATH_OUTSIDE_SCOPE"));
    let odata = structured(&outside);
    assert_eq!(
        (
            odata["write_outcome"].as_str(),
            odata["recovery"]["code"].as_str(),
            odata["recovery"]["retry"]["retryable"].as_bool(),
            odata["recovery"]["next_action"]["tool"].as_str(),
        ),
        (
            Some("rejected_before_execution"),
            Some("SOURCE_PATH_OUTSIDE_SCOPE"),
            Some(false),
            Some("project_resolve"),
        )
    );
}

#[tokio::test]
async fn noncurrent_attempt_is_refused_before_capture() {
    let (session, requests) = scripted_server(vec![capture_ticket(Uuid::new_v4())]).await;
    let mut mcp = Mcp::new(session);
    let (reply, announced) = exchange(&mut mcp, None, Duration::from_secs(2)).await;
    assert_eq!(structured(&reply)["error"]["code"], "STALE_CLAIM");
    assert!(announced.is_none());
    let requests = requests.await.unwrap();
    assert_eq!(
        requests[0].path,
        "/v1/projects/project/tickets/task?source_attempt=true"
    );
}
