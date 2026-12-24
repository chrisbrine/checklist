use super::*;
use crate::commands::mcp::tests::upload_retry::{Reply, scripted_server};

fn revoked_scope() -> Reply {
    Reply::Check(Box::new(|r| {
        assert_eq!(
            r.path,
            "/v1/projects/project/tickets/task?source_attempt=true"
        );
        (
            "403 Forbidden",
            json!({"error": {"code": "NOT_AUTHORIZED"}}),
        )
    }))
}

fn operation(state: State) -> Operation {
    let args = json!({"project_id": "project", "task_id": "task", "attempt_id": Uuid::new_v4(), "ticket_revision": 1, "attempt_revision": 1});
    Operation {
        selection: SourceSelection::parse(&args, &json!(1)).unwrap(),
        expires_at: Instant::now() + REPLAY_WINDOW,
        state,
    }
}

async fn read_sc(mcp: &mut Mcp, cmd: Uuid, method: &str, proj: &str) -> Value {
    let mut verify = |_| std::future::ready(Ok(None));
    let mut check = LiveBinding::new(None, &mut verify);
    let args = json!({"operation_id": cmd, "project_id": proj});
    let req = json!({"jsonrpc": "2.0", "id": 1, "params": {"name": method, "arguments": args}});
    let dl = Instant::now() + Duration::from_secs(2);
    read(mcp, &req, dl, &mut check).await.unwrap()["result"]["structuredContent"].take()
}

fn mcp_with_cached(session: Session, cmd: Uuid, data: Value) -> Mcp {
    let mut mcp = Mcp::new(session);
    let body = json!({"command_id": cmd, "command_outcome": "succeeded", "data": data});
    mcp.source_operations
        .insert(cmd, operation(State::Finished(setup_result(body))));
    mcp
}

async fn assert_revoked(local: Operation, cmd: Uuid, method: &str) {
    let (session, requests) = scripted_server(vec![revoked_scope()]).await;
    let mut mcp = Mcp::new(session);
    mcp.source_operations.insert(cmd, local);
    assert!(!mcp.can_release_checkout());
    let data = read_sc(&mut mcp, cmd, method, "project").await;
    assert_eq!(data["error"]["code"], "NOT_AUTHORIZED");
    assert_eq!(data["write_outcome"], "rejected_before_execution");
    assert_eq!(data["recovery"]["retry"]["intent_policy"], "do_not_retry");
    assert!(data.get("state").is_none() && data.get("operation_id").is_none());
    assert_eq!(requests.await.unwrap().len(), 1);
}

#[tokio::test]
async fn expired_source_result_releases_checkout_and_reconciles_via_command_status() {
    let cmd = Uuid::new_v4();
    let ok = json!({"command_id": cmd, "command_outcome": "succeeded", "data": {"capture_id": "cap-evicted"}, "reconciliation": {"method": "source_capture_register"}});
    let (session, requests) = scripted_server(vec![Reply::Json("200 OK", ok)]).await;
    let mut mcp = Mcp::new(session);
    let mut local = operation(State::Finished(failed().0));
    local.expires_at = Instant::now();
    mcp.source_operations.insert(cmd, local);
    assert!(mcp.can_release_checkout());
    let req = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "operation_wait", "arguments": {"project_id": "project", "operation_id": cmd}}});
    let mut verify = |_| std::future::ready(Ok(None));
    let mut check = LiveBinding::new(None, &mut verify);
    let dl = Instant::now() + Duration::from_secs(2);
    assert!(read(&mut mcp, &req, dl, &mut check).await.is_none());
    let nf = json!({"jsonrpc": "2.0", "id": 1, "result": {"isError": true, "structuredContent": {"error": {"code": "NOT_FOUND"}}}});
    let op = parse_operation_read(&req).unwrap();
    let rec = reconcile_missing(&mcp.session, op, nf, &mut check).await;
    let d = &rec["result"]["structuredContent"];
    assert_eq!(d["state"], "succeeded");
    assert_eq!(d["wait"]["finished"], true);
    assert_eq!(d["data"]["capture_id"], "cap-evicted");
    let path = format!("/v1/commands/{cmd}?project_id=project");
    assert_eq!(requests.await.unwrap()[0].path, path);
}

#[tokio::test]
async fn source_operation_scope_is_current_for_running_failed_and_unknown_states() {
    let cmd = Uuid::new_v4();
    let task = tokio::spawn(std::future::pending::<Completed>());
    assert_revoked(operation(State::Running(task, None)), cmd, "operation_get").await;
    assert_revoked(operation(State::Finished(failed().0)), cmd, "operation_get").await;
    let err = crate::commands::Error::Unknown(cmd).into();
    let unknown = super::super::source::result_content(Err(err));
    assert_revoked(operation(State::Finished(unknown)), cmd, "operation_get").await;
}

#[tokio::test]
async fn source_operation_rechecks_server_scope_after_the_wait() {
    let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let done = Arc::clone(&flag);
    let work = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        done.store(true, std::sync::atomic::Ordering::SeqCst);
        failed()
    });
    let op = operation(State::Running(work, None));
    assert_revoked(op, Uuid::new_v4(), "operation_wait").await;
    assert!(flag.load(std::sync::atomic::Ordering::SeqCst));
}

#[tokio::test]
async fn completed_capture_never_exposes_unverified_evidence() {
    let cmd = Uuid::new_v4();
    let busy = json!({"command_id": cmd, "error": {"code": "RECEIPT_UNAVAILABLE", "details": {"reason": "output_busy", "retryable": true}}});
    let (session, requests) = scripted_server(vec![
        Reply::Json(
            "403 Forbidden",
            json!({"error": {"code": "NOT_AUTHORIZED"}}),
        ),
        Reply::Json("404 Not Found", json!({"error": {"code": "NOT_FOUND"}})),
        Reply::Json("409 Conflict", busy),
        revoked_scope(),
    ])
    .await;
    let mut mcp = mcp_with_cached(session, cmd, json!({"capture_id": "private"}));
    for code in ["NOT_AUTHORIZED", "OPERATION_NOT_FOUND", "NOT_AUTHORIZED"] {
        let c = read_sc(&mut mcp, cmd, "operation_wait", "project").await;
        assert_unverified_refusal(&c, cmd, code);
    }
    assert_eq!(requests.await.unwrap().len(), 4);
}

fn assert_unverified_refusal(c: &Value, cmd: Uuid, code: &str) {
    assert_eq!(c["error"]["code"], code);
    assert!(c.get("operation_id").is_none() && !c.to_string().contains("private"));
    if code == "OPERATION_NOT_FOUND" {
        let args = json!({"command_id": cmd, "project_id": "project"});
        assert_eq!(c["recovery"]["next_action"]["tool"], "command_status");
        assert_eq!(c["recovery"]["next_action"]["arguments"], args);
        assert_eq!(c["reconciliation"]["next_read"]["tool"], "command_status");
    }
}

#[tokio::test]
async fn authorize_result_receipt_parity_and_uncertain_wait_guidance() {
    let cmd = Uuid::new_v4();
    let warn = json!([{"code": "ACCIDENTAL_TICKET_OUTPUT"}]);
    let ok = |o, d| {
        Reply::Json(
            "200 OK",
            json!({"command_id": cmd, "command_outcome": o, "data": d}),
        )
    };
    let rej = json!({"command_id": cmd, "command_outcome": "rejected", "error": {"code": "STALE_CLAIM", "details": {}}});
    let unavail = json!({"error": {"code": "STORE_UNAVAILABLE"}});
    let ticket = json!({"data": {"id": "task", "project_id": "project"}});
    let (session, requests) = scripted_server(vec![
        ok("succeeded", json!({"capture_id": "cap-1"})),
        ok("committed", json!({"capture_id": "server-real"})),
        ok("historical", json!({"state": "succeeded"})),
        Reply::Json("409 Conflict", rej),
        Reply::Json("503 Service Unavailable", unavail),
        Reply::Json("200 OK", ticket),
    ])
    .await;
    let cached = json!({"capture_id": "cap-1", "warnings": warn});
    let mut mcp = mcp_with_cached(session, cmd, cached);
    let first = read_sc(&mut mcp, cmd, "operation_wait", "project").await;
    assert_eq!(first["data"]["warnings"], warn);
    let stale_body = json!({"command_id": cmd, "command_outcome": "succeeded", "data": {"capture_id": "cached-private", "warnings": warn}});
    mcp.source_operations.update(cmd, &setup_result(stale_body));
    let committed = read_sc(&mut mcp, cmd, "operation_get", "project").await;
    assert_eq!(committed["data"]["capture_id"], "server-real");
    assert!(!committed.to_string().contains("cached-private"));
    let hist = read_sc(&mut mcp, cmd, "operation_wait", "project").await;
    assert_eq!(hist["state"], "succeeded");
    let refused = read_sc(&mut mcp, cmd, "operation_wait", "project").await;
    assert_eq!(refused["error"]["code"], "STALE_CLAIM");
    let d = read_sc(&mut mcp, cmd, "operation_wait", "project").await;
    assert_eq!(d["waiting_reason"], "receipt_unavailable");
    assert_eq!(d["recovery"]["next_action"]["tool"], "command_status");
    assert_eq!(d["reconciliation"]["next_read"]["tool"], "command_status");
    let wrong = read_sc(&mut mcp, cmd, "operation_get", "other-project").await;
    assert_eq!(wrong["error"]["code"], "OPERATION_NOT_FOUND");
    assert_eq!(wrong["recovery"]["next_action"]["tool"], "service_info");
    assert!(!wrong.to_string().contains("\"project\"") && requests.await.unwrap().len() == 6);
}

#[tokio::test]
async fn permanent_receipt_refusal_preserves_guidance_without_releasing_capture() {
    let cmd = Uuid::new_v4();
    let details =
        json!({"reason": "authority_changed", "retryable": false, "next_step": "Read records."});
    let refusal =
        json!({"command_id": cmd, "error": {"code": "RECEIPT_UNAVAILABLE", "details": details}});
    let (session, requests) = scripted_server(vec![Reply::Json("409 Conflict", refusal)]).await;
    let mut mcp = mcp_with_cached(session, cmd, json!({"capture_id": "private"}));
    let c = read_sc(&mut mcp, cmd, "operation_wait", "project").await;
    assert_eq!(c["error"]["code"], "RECEIPT_UNAVAILABLE");
    assert_eq!(c["error"]["details"], details);
    assert_eq!(c["write_outcome"], "unknown");
    assert_eq!(c["recovery"]["retry"]["retryable"], false);
    assert_eq!(c["recovery"]["retry"]["intent_policy"], "do_not_retry");
    assert!(
        c.get("operation_id").is_none()
            && c.get("state").is_none()
            && !c.to_string().contains("private")
    );
    assert_eq!(requests.await.unwrap().len(), 1);
}
