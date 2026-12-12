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
    let selection = serde_json::from_value(json!({
        "project_id":"project","task_id":"task","attempt_id":Uuid::new_v4(),
        "ticket_revision":1,"attempt_revision":1
    }))
    .unwrap();
    Operation {
        selection,
        expires_at: Instant::now() + REPLAY_WINDOW,
        state,
    }
}

async fn assert_revoked(local: Operation, command: Uuid, method: &str) {
    let (session, requests) = scripted_server(vec![revoked_scope()]).await;
    let mut mcp = Mcp::new(session);
    mcp.source_operations.insert(command, local);
    assert!(!mcp.can_release_checkout());
    let mut verify = |_| std::future::ready(Ok(None));
    let mut check = LiveBinding::new(None, &mut verify);
    let reply = read(
        &mut mcp,
        &operation_request(command, method),
        Instant::now() + Duration::from_secs(2),
        &mut check,
    )
    .await
    .unwrap();
    let data = &reply["result"]["structuredContent"];
    assert_eq!(data["error"]["code"], "NOT_AUTHORIZED");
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
