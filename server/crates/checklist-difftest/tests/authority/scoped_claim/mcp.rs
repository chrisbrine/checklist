use super::*;
use checklist_domain::authority::FILE_SCOPE_PROOF_META;
use checklist_store_admission::{CommandOutcome, TransactionWork};
use checklist_store_runtime::identity::{AgentAction, AgentCommand};

const PROTOCOL: &str = checklist_client::commands::mcp::PROTOCOL;

#[path = "mcp/body_budget.rs"]
mod body_budget;
pub(crate) use body_budget::signed_scope_mcp_request_budget;

pub(crate) async fn signed_scope_mcp_replay() {
    let case = Case::build(|n| format!("scope-mcp-{n}"), "codex_container").await;
    case.fixture.store.prepare_event_window().await.unwrap();
    case.ticket(PROJECT, "historical", false, false).await;
    case.ticket(PROJECT, "mcp-claim", false, false).await;
    let (endpoint, server) = serve_mcp(&case.fixture).await;
    let access = &case.agents[0].session.access_token;
    signed_claim(&case, &endpoint, access).await;
    let mut historical = claim_args("historical");
    historical["file_scopes"][0]["root_id"] = json!("primary");
    let id = seed_historical_receipt(&case, access, &historical).await;
    let reply = mcp_call(
        &endpoint,
        access,
        "work_claim",
        &mcp_args(historical.clone(), &id),
        json!({}),
    )
    .await;
    assert_eq!(reply["command_id"], id, "{reply}");
    assert_eq!(reply["error"]["code"], "FILE_ACCESS_REQUIRED");

    let fresh = case
        .fixture
        .service
        .mint_for_file_scopes(access, None)
        .await
        .unwrap()
        .0;
    let args = mcp_args(historical, &fresh.command_id.to_string());
    let reply = mcp_call(
        &endpoint,
        access,
        "work_claim",
        &args,
        json!({"checklist/command-admission":fresh.proof()}),
    )
    .await;
    assert_eq!(reply["error"]["code"], "INVALID_INPUT", "{reply}");
    server.abort();
    let _ = server.await;
}

async fn signed_claim(case: &Case, endpoint: &str, access: &str) {
    let args = claim_args("mcp-claim");
    let (admission, binding, _) = case
        .fixture
        .service
        .mint_for_file_scopes(access, None)
        .await
        .unwrap();
    let proof = signed(
        case,
        "work_claim",
        &args,
        (admission.command_id.as_uuid(), admission.proof(), binding),
        &["app.rs"],
    );
    let id = admission.command_id.to_string();
    let args = mcp_args(args, &id);
    let reply = mcp_call(
        endpoint,
        access,
        "work_claim",
        &args,
        json!({
            FILE_SCOPE_PROOF_META: proof, "checklist/command-admission":admission.proof(),
        }),
    )
    .await;
    assert_eq!(reply["command_id"], id, "{reply}");
    assert_eq!(
        reply["data"]["file_scopes"][0]["canonical_key"],
        "/shared/app.rs"
    );
}

fn mcp_args(mut args: Value, id: &str) -> Value {
    args["project_id"] = json!(PROJECT);
    args["command_id"] = json!(id);
    args
}

async fn seed_historical_receipt(case: &Case, access: &str, args: &Value) -> String {
    let service = &case.fixture.service;
    let admission = service.mint_for_file_scopes(access, None).await.unwrap().0;
    let id = admission.command_id.to_string();
    let command = AgentCommand {
        project: PROJECT,
        action: AgentAction {
            method: "work_claim",
            capability: "work_claim",
            role: "worker",
            permission: Permission::Write,
        },
        mutation: Mutation {
            command_id: &id,
            admission: Some(admission.proof()),
            signature: None,
        },
        args,
    };
    let receipt = service
        .submit_agent(access, command, async |_| {
            Ok(TransactionWork::new(CommandOutcome::Complete(
                Terminal::Failure {
                    code: "FILE_ACCESS_REQUIRED".into(),
                    body: None,
                },
            )))
        })
        .await
        .unwrap();
    assert_eq!(failure(receipt), "FILE_ACCESS_REQUIRED");
    id
}

async fn serve_mcp(fixture: &Fixture) -> (String, tokio::task::JoinHandle<()>) {
    let registry = fixture.registry(Origin::parse(ORIGIN).unwrap());
    let routers = registry.routers();
    let permits = std::sync::Arc::new(tokio::sync::Semaphore::new(
        checklist_api::base::limits::TRANSIENT_BYTES,
    ));
    let router = registry
        .protect_mcp(routers.mcp)
        .merge(routers.ordinary)
        .layer(axum::Extension(permits));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (endpoint, server)
}

async fn mcp_call(endpoint: &str, access: &str, method: &str, args: &Value, meta: Value) -> Value {
    let body = mcp_wire(method, args, meta);
    let reply = mcp_request(endpoint, access, method, body)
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

fn mcp_wire(method: &str, args: &Value, mut meta: Value) -> String {
    meta["io.modelcontextprotocol/protocolVersion"] = json!(PROTOCOL);
    meta["io.modelcontextprotocol/clientInfo"] = json!({"name":"authority fixture","version":"1"});
    meta["io.modelcontextprotocol/clientCapabilities"] = json!({});
    json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
        "params":{"name":method,"arguments":args,"_meta":meta}})
    .to_string()
}

fn mcp_request(
    endpoint: &str,
    access: &str,
    method: &str,
    body: String,
) -> reqwest::RequestBuilder {
    reqwest::Client::new()
        .post(format!("{endpoint}/mcp"))
        .bearer_auth(access)
        .header("Mcp-Protocol-Version", PROTOCOL)
        .header("Mcp-Method", "tools/call")
        .header("Mcp-Name", method)
        .header("Accept", "application/json, text/event-stream")
        .header("Content-Type", "application/json")
        .timeout(Duration::from_secs(10))
        .body(body)
}

pub(super) async fn claim_frozen_batch(case: &Case, claim: Value, files: &[&str]) {
    let agent = &case.agents[0].session;
    sqlx::query(
        "UPDATE checklist.project_grants SET capabilities='[\"batch_claim\"]'
                 WHERE project_id=$1 AND issuer_id=$2",
    )
    .bind(PROJECT)
    .bind(&agent.issuer_id)
    .execute(&case.fixture.pool)
    .await
    .unwrap();
    let (endpoint, server) = serve_mcp(&case.fixture).await;
    let access = &agent.access_token;
    let batch = json!({"project_id":PROJECT,"batch_id":claim["batch_id"]});
    let read = mcp_call(&endpoint, access, "batch_get", &batch, json!({})).await;
    assert_eq!(read["error"]["code"], "FORBIDDEN");
    let admission = mint_batch(&endpoint, access, batch).await;
    let frozen: Vec<checklist_domain::authority::RequestedFile> =
        serde_json::from_value(admission["frozen_file_scopes"].clone()).unwrap();
    let paths: Vec<_> = files.iter().map(|name| format!("/shared/{name}")).collect();
    assert_eq!(
        frozen.iter().map(|file| &file.path).collect::<Vec<_>>(),
        paths.iter().collect::<Vec<_>>()
    );
    let reply = claim_with_admission(case, &endpoint, access, claim, admission, files).await;
    assert_eq!(
        reply["data"]["claims"]
            .as_array()
            .unwrap_or_else(|| panic!("{reply}"))
            .len(),
        files.len()
    );
    server.abort();
    let _ = server.await;
}

async fn mint_batch(endpoint: &str, access: &str, batch: Value) -> Value {
    let reply = reqwest::Client::new()
        .post(format!("{endpoint}/v1/command-admissions"))
        .bearer_auth(access)
        .header("Content-Type", "application/json")
        .body(json!({"file_scope":true,"batch_claim":batch}).to_string())
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    serde_json::from_slice(&reply.bytes().await.unwrap()).unwrap()
}

async fn claim_with_admission(
    case: &Case,
    endpoint: &str,
    access: &str,
    args: Value,
    wire: Value,
    files: &[&str],
) -> Value {
    let command = wire["command_id"].as_str().unwrap();
    let admission = wire["command_admission"].as_str().unwrap();
    let binding = serde_json::from_value(wire["file_scope_binding"].clone()).unwrap();
    let proof = signed(
        case,
        "batch_claim",
        &args,
        (command.parse().unwrap(), admission, binding),
        files,
    );
    let args = mcp_args(args, command);
    mcp_call(
        endpoint,
        access,
        "batch_claim",
        &args,
        json!({
            FILE_SCOPE_PROOF_META:proof,"checklist/command-admission":wire["command_admission"],
        }),
    )
    .await
}
