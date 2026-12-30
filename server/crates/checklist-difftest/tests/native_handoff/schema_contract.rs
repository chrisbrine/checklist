use super::identity_fixture::{OTHER_PROJECT, PROJECT};
use super::service::{Case, TASK, rejected, success};
use checklist_client::commands::mcp::PROTOCOL;
use checklist_domain::identity::Origin;
use checklist_store_runtime::native_handoff::START;
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};

#[checklist_test_pg::pg_test]
async fn codex_preparation_checks_revision_and_returns_guidance() {
    let case = Case::new("codex_desktop").await;
    seed_triage(&case).await;
    let stale = case
        .worker(
            &case.starter,
            START,
            json!({"task_id":TASK,"expected_revision":2}),
        )
        .await
        .unwrap();
    rejected(stale, "REVISION_CONFLICT");
    let pending = success(
        case.worker(
            &case.starter,
            START,
            json!({"task_id":TASK,"expected_revision":1}),
        )
        .await
        .unwrap(),
    );
    assert_eq!(pending["state"], "prepared", "{pending}");
    assert_eq!(pending["started"], false);
    assert_eq!(
        pending["host_request"]["workspace"]["id"],
        case.binding.workspace_id
    );
    assert_eq!(pending["fallback"]["owner_send_required"], true);
    assert_eq!(pending["triage_membership"]["triage_id"], "handoff-triage");
    let guidance = "H-T1 \"Review batch\"";
    assert!(
        pending["host_request"]["prompt"]
            .as_str()
            .unwrap()
            .contains(guidance)
    );
    assert!(
        pending["fallback"]["instruction"]
            .as_str()
            .unwrap()
            .contains(guidance)
    );
}

#[checklist_test_pg::pg_test]
async fn scoped_service_status_shows_writer_and_rejects_foreign_scope() {
    let case = Case::new("codex_desktop").await;
    seed_triage(&case).await;
    let (url, server) = serve(&case).await;
    let mut writer = case.db.pool.begin().await.unwrap();
    sqlx::query("UPDATE checklist.tickets SET title=title WHERE project_id=$1 AND id=$2")
        .bind(PROJECT)
        .bind(TASK)
        .execute(&mut *writer)
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let info = service_info(&url, &case, json!({"project_id":PROJECT})).await;
    assert_eq!(info["caller"]["project_id"], PROJECT, "{info}");
    assert_eq!(info["caller"]["session_id"], case.starter.issuer_id);
    assert_eq!(
        info["caller"]["orchestrated_triage"]["triage_id"],
        "handoff-triage"
    );
    assert_eq!(
        info["caller"]["orchestrated_triage"]["orchestration_connection"],
        "current"
    );
    assert_eq!(info["native_recovery"], json!([]));
    assert_eq!(info["native_reply_listener"]["state"], "disabled");
    assert_writer_hold(&info);
    writer.rollback().await.unwrap();
    let clear = service_info(&url, &case, json!({})).await;
    assert_eq!(clear["busy_periods"]["active"], json!([]), "{clear}");
    let refused = service_info(&url, &case, json!({"project_id":OTHER_PROJECT})).await;
    assert_eq!(refused["error"]["code"], "FORBIDDEN", "{refused}");
    server.abort();
}

/// The status reply reports an active writer hold longer than one second.
pub(super) fn assert_writer_hold(info: &Value) {
    let holds = info["busy_periods"]["active"].as_array().unwrap();
    assert!(
        holds
            .iter()
            .any(|h| h["resource"] == "writer" && h["duration_ms"].as_f64().unwrap() > 1000.0),
        "{info}"
    );
}

pub(super) async fn seed_triage(case: &Case) {
    sqlx::query(
        "WITH triage AS (
            INSERT INTO checklist.triages(project_id,id,key,revision,name)
            VALUES($1,'handoff-triage','H-T1',1,'Review batch')
         ), holder AS (
            INSERT INTO checklist.triage_orchestrations(project_id,id,revision,triage_id,session_id,authorization_generation,state)
            SELECT $1,'handoff-orchestration',1,'handoff-triage',id,authorization_generation,'active'
            FROM checklist.sessions WHERE id=$3
         )
         INSERT INTO checklist.triage_memberships(project_id,id,revision,triage_id,task_id,joined_at)
         VALUES($1,'handoff-member',1,'handoff-triage',$2,statement_timestamp())",
    ).bind(PROJECT).bind(TASK).bind(&case.starter.issuer_id).execute(&case.db.pool).await.unwrap();
}

pub(super) async fn serve(case: &Case) -> (String, tokio::task::JoinHandle<()>) {
    let registry = case
        .db
        .registry(Origin::parse("https://identity.example").unwrap());
    let router = registry
        .protect_mcp(registry.routers().mcp)
        .layer(axum::Extension(Arc::new(tokio::sync::Semaphore::new(
            checklist_api::base::limits::TRANSIENT_BYTES,
        ))));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    (
        url,
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() }),
    )
}

pub(super) async fn service_info(url: &str, case: &Case, args: Value) -> Value {
    service_info_as(url, &case.starter.access_token, args).await
}

pub(super) async fn service_info_as(url: &str, token: &str, args: Value) -> Value {
    let request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
        "name":"service_info","arguments":args,"_meta":{
            "io.modelcontextprotocol/protocolVersion":PROTOCOL,
            "io.modelcontextprotocol/clientInfo":{"name":"status fixture","version":"1"},
            "io.modelcontextprotocol/clientCapabilities":{}}}});
    let reply = reqwest::Client::new()
        .post(url)
        .bearer_auth(token)
        .header("Mcp-Protocol-Version", PROTOCOL)
        .header("Mcp-Method", "tools/call")
        .header("Mcp-Name", "service_info")
        .header("Accept", "application/json, text/event-stream")
        .header("Content-Type", "application/json")
        .timeout(Duration::from_secs(10))
        .body(request.to_string())
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let reply: Value = serde_json::from_slice(&reply.bytes().await.unwrap()).unwrap();
    let result = &reply["result"]["structuredContent"];
    assert!(result.is_object(), "{reply}");
    result.clone()
}
