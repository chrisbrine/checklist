use super::*;
use crate::commands::mcp::tests::upload_retry::{Reply, scripted_server};

fn operation_request(id: Uuid, method: &str) -> Value {
    json!({
        "jsonrpc":"2.0","id":1,"params":{
            "name":method,"arguments":{"operation_id":id,"project_id":"project"}
        }
    })
}

fn revoked_scope() -> Reply {
    Reply::Check(Box::new(|request| {
        assert_eq!(
            request.path,
            "/v1/projects/project/tickets/task?source_attempt=true"
        );
        ("403 Forbidden", json!({"error":{"code":"NOT_AUTHORIZED"}}))
    }))
}

fn operation(state: State) -> Operation {
    let selection = SourceSelection::parse(
        &json!({
            "project_id":"project","task_id":"task","attempt_id":Uuid::new_v4(),
            "ticket_revision":1,"attempt_revision":1
        }),
        &json!(1),
    )
    .unwrap();
    Operation {
        selection,
        expires_at: Instant::now() + REPLAY_WINDOW,
        state,
    }
}

async fn read_local(mcp: &mut Mcp, command: Uuid, method: &str) -> Value {
    let mut verify = |_| std::future::ready(Ok(None));
    let mut check = LiveBinding::new(None, &mut verify);
    read(
        mcp,
        &operation_request(command, method),
        Instant::now() + Duration::from_secs(2),
        &mut check,
    )
    .await
    .unwrap()
}

async fn assert_revoked(local: Operation, command: Uuid, method: &str) {
    let (session, requests) = scripted_server(vec![revoked_scope()]).await;
    let mut mcp = Mcp::new(session);
    mcp.source_operations.insert(command, local);
    assert!(!mcp.can_release_checkout());
    let reply = read_local(&mut mcp, command, method).await;
    let data = &reply["result"]["structuredContent"];
    assert_eq!(data["error"]["code"], "NOT_AUTHORIZED");
    assert_eq!(data["write_outcome"], "rejected_before_execution");
    assert_eq!(data["recovery"]["retry"]["intent_policy"], "do_not_retry");
    assert!(data.get("state").is_none());
    assert!(data.get("operation_id").is_none());
    assert_eq!(requests.await.unwrap().len(), 1);
}

#[tokio::test]
async fn expired_source_result_releases_its_checkout() {
    let (session, requests) = scripted_server(Vec::new()).await;
    let mut mcp = Mcp::new(session);
    let (failure, _) = failed();
    let mut local = operation(State::Finished(failure));
    local.expires_at = Instant::now();
    mcp.source_operations.insert(Uuid::new_v4(), local);
    assert!(mcp.can_release_checkout());
    assert!(requests.await.unwrap().is_empty());
}

#[tokio::test]
async fn source_operation_scope_is_current_for_running_failed_and_unknown_states() {
    let command = Uuid::new_v4();
    let task = tokio::spawn(std::future::pending::<Completed>());
    assert_revoked(
        operation(State::Running(task, None)),
        command,
        "operation_get",
    )
    .await;

    let (failure, _) = failed();
    assert_revoked(
        operation(State::Finished(failure)),
        command,
        "operation_get",
    )
    .await;

    let unknown =
        super::super::source::result_content(Err(crate::commands::Error::Unknown(command).into()));
    assert_revoked(
        operation(State::Finished(unknown)),
        command,
        "operation_get",
    )
    .await;
}

#[tokio::test]
async fn source_operation_rechecks_server_scope_after_the_wait() {
    let command = Uuid::new_v4();
    let finished = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let completed = Arc::clone(&finished);
    let work = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        completed.store(true, std::sync::atomic::Ordering::SeqCst);
        failed()
    });
    assert_revoked(
        operation(State::Running(work, None)),
        command,
        "operation_wait",
    )
    .await;
    assert!(finished.load(std::sync::atomic::Ordering::SeqCst));
}

#[tokio::test]
async fn completed_capture_never_exposes_unverified_evidence() {
    let command = Uuid::new_v4();
    let receipt = json!({"command_id":command,"command_outcome":"succeeded",
        "data":{"capture_id":"private","sha256":"ab".repeat(32)}});
    let denied = || Reply::Json("403 Forbidden", json!({"error":{"code":"NOT_AUTHORIZED"}}));
    let mut mismatch = receipt.clone();
    mismatch["data"]["sha256"] = json!("cd".repeat(32));
    let (session, requests) = scripted_server(vec![
        denied(),
        Reply::Json("404 Not Found", json!({"error":{"code":"NOT_FOUND"}})),
        Reply::Json("200 OK", mismatch),
        Reply::Json(
            "409 Conflict",
            json!({"command_id":command,"error":{"code":"RECEIPT_UNAVAILABLE","details":{
                "reason":"output_busy","retryable":true,"next_step":"Retry the same read."}}}),
        ),
        revoked_scope(),
    ])
    .await;
    let mut mcp = Mcp::new(session);
    let done = operation(State::Finished(setup_result(receipt)));
    mcp.source_operations.insert(command, done);
    for code in [
        "NOT_AUTHORIZED",
        "OPERATION_NOT_FOUND",
        "OPERATION_NOT_FOUND",
        "NOT_AUTHORIZED",
    ] {
        let result = read_local(&mut mcp, command, "operation_wait").await;
        let content = &result["result"]["structuredContent"];
        assert_eq!(content["error"]["code"], code);
        assert!(content.get("operation_id").is_none());
        assert!(!result.to_string().contains("private"));
    }
    assert_eq!(requests.await.unwrap().len(), 5);
}

#[tokio::test]
async fn permanent_receipt_refusal_preserves_guidance_without_releasing_capture() {
    let command = Uuid::new_v4();
    let details = json!({"reason":"authority_changed","retryable":false,
        "next_step":"Read the changed records with current access."});
    let refusal = json!({"command_id":command,
        "error":{"code":"RECEIPT_UNAVAILABLE","details":details}});
    let (session, requests) = scripted_server(vec![Reply::Json("409 Conflict", refusal)]).await;
    let mut mcp = Mcp::new(session);
    let cached = setup_result(json!({"command_id":command,"command_outcome":"succeeded",
        "data":{"capture_id":"private"}}));
    mcp.source_operations
        .insert(command, operation(State::Finished(cached)));
    let result = read_local(&mut mcp, command, "operation_wait").await;
    let content = &result["result"]["structuredContent"];
    assert_eq!(content["error"]["code"], "RECEIPT_UNAVAILABLE");
    assert_eq!(content["error"]["details"], details);
    assert_eq!(content["write_outcome"], "unknown");
    assert_eq!(content["recovery"]["code"], "RECEIPT_UNAVAILABLE");
    assert_eq!(content["recovery"]["retry"]["retryable"], false);
    assert_eq!(
        content["recovery"]["retry"]["intent_policy"],
        "do_not_retry"
    );
    assert!(content.get("operation_id").is_none());
    assert!(content.get("state").is_none());
    assert!(!result.to_string().contains("private"));
    assert_eq!(requests.await.unwrap().len(), 1);
}
