//! PostgreSQL 19 end-to-end tests exercising the real `checklist-api-registry` `Registry`,
//! `FrameBudget`, `StreamAuthority`, pending notes, raw reads (`session_inbox`),
//! legacy `2025-11-25` MCP sessions, and `checklist-client-transport::mcp::post` (CL-724).
//!
//! Runs automatically when `CHECKLIST_TEST_DATABASE_URL` is configured (service gates).

use super::bench_gate;
use super::identity_fixture::{Fixture, Key, machine_approval, native_binding};
use axum::{
    Extension,
    http::{Extensions, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use axum_server::tls_rustls::RustlsConfig;
use checklist_api::base::{framing::FrameBudget, mcp::wire_format::MCP_RESULT_FORMAT_HEADER};
use checklist_api_registry::registry::{Config, Registry};
use checklist_client_transport::{
    health::Trust,
    http::Clients,
    mcp::{PROTOCOL, post},
};
use checklist_domain::identity::{KeyPurpose, Origin, Permission};
use rcgen::{
    BasicConstraints, CertificateParams, CertifiedIssuer, ExtendedKeyUsagePurpose, IsCa, KeyPair,
};
use serde_json::{Value, json};
use std::{net::TcpListener, time::Duration};
use tokio::task::JoinHandle;

struct PgServer {
    origin: String,
    ca_pem: String,
    handle: JoinHandle<()>,
}

impl Drop for PgServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn start_pg_server(fixture: &Fixture) -> PgServer {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!(
        "https://localhost:{}",
        listener.local_addr().unwrap().port()
    );
    let mut ca = CertificateParams::default();
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let issuer = CertifiedIssuer::self_signed(ca, KeyPair::generate().unwrap()).unwrap();
    let mut leaf = CertificateParams::new(vec!["localhost".to_owned()]).unwrap();
    leaf.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let key = KeyPair::generate().unwrap();
    let signed = leaf.signed_by(&key, &issuer).unwrap();
    let tls = RustlsConfig::from_pem(signed.pem().into_bytes(), key.serialize_pem().into_bytes())
        .await
        .unwrap();
    let budget = FrameBudget::default();
    let (_, wakes) = tokio::sync::watch::channel(());
    let registry = Registry::new(
        Config {
            objects: None,
            transfer_origin: None,
            origin: Origin::parse(&origin).unwrap(),
            key_version: 1,
            cursor_key: [72; 32],
            verifier: [39; 32],
            identity: fixture.service.clone(),
            store: fixture.store.clone(),
            pool: fixture.pool.clone(),
        },
        wakes,
        project_json,
        project_raw,
        reserve_budget,
    );
    let routers = registry.routers();
    let app = routers.ordinary.merge(routers.mcp).layer(Extension(budget));
    let handle = tokio::spawn(async move {
        axum_server::from_tcp_rustls(listener, tls)
            .unwrap()
            .serve(app.into_make_service())
            .await
            .unwrap();
    });
    PgServer {
        origin,
        ca_pem: issuer.pem(),
        handle,
    }
}

fn project_json(ext: &Extensions, data: &Value) -> Response {
    match ext.get::<FrameBudget>() {
        Some(b) => b
            .project_json(data)
            .map_or_else(|e| e.status().into_response(), IntoResponse::into_response),
        None => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

fn project_raw(ext: &Extensions, data: String) -> Response {
    let Some(b) = ext.get::<FrameBudget>() else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    match b.project(|out| out.write_all(data.as_bytes())) {
        Ok(p) => ([(header::CONTENT_TYPE, "application/json")], p).into_response(),
        Err(e) => e.status().into_response(),
    }
}

fn reserve_budget(ext: &Extensions, bytes: usize) -> Option<tokio::sync::OwnedSemaphorePermit> {
    ext.get::<FrameBudget>()?.reserve(bytes).ok()
}

async fn enroll_worker_token(fixture: &Fixture) -> String {
    let key = Key::new();
    let mut binding = native_binding();
    binding.provider = "codex".into();
    binding.binding_scope = "codex_container".into();
    binding.roles = ["worker".into()].into();
    binding.capabilities = ["service_info".into(), "session_inbox".into()].into();
    binding.conversation = "cl724-pg-worker".into();
    let mut approval = machine_approval(Permission::Write);
    approval.workspaces[0].binding_scope = "codex_container".into();
    approval.workspaces[0].capabilities = binding.capabilities.clone();
    let machine = fixture
        .enroll_machine_target(
            &key,
            key.target("cl724-pg-machine", KeyPurpose::MachineAttestation),
            approval,
        )
        .await;
    fixture.agent(&key, &machine, &binding).await.access_token
}

async fn post_modern_without_header(
    clients: &Clients,
    url: &str,
    token: &str,
    tool: &str,
) -> Value {
    let resp = clients
        .pooled
        .post(url)
        .bearer_auth(token)
        .header("content-type", "application/json")
        .header("accept", "application/json")
        .header("mcp-protocol-version", PROTOCOL)
        .header("mcp-method", "tools/call")
        .header("mcp-name", tool)
        .body(
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {
                    "name": tool,
                    "arguments": {},
                    "_meta": {"io.modelcontextprotocol/protocolVersion": PROTOCOL}
                }
            })
            .to_string(),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert!(resp.headers().get(MCP_RESULT_FORMAT_HEADER).is_none());
    serde_json::from_str(&resp.text().await.unwrap()).unwrap()
}

async fn verify_legacy_2025_session(clients: &Clients, url: &str, token: &str) {
    let init = clients
        .pooled
        .post(url)
        .bearer_auth(token)
        .header("content-type", "application/json")
        .body(
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "initialize",
                "params": {"protocolVersion": "2025-11-25"}
            })
            .to_string(),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(init.status(), 200);
    let sid = init
        .headers()
        .get("mcp-session-id")
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    let leg = clients
        .pooled
        .post(url)
        .bearer_auth(token)
        .header("content-type", "application/json")
        .header("mcp-session-id", &sid)
        .header("mcp-protocol-version", "2025-11-25")
        .header(MCP_RESULT_FORMAT_HEADER, HeaderValue::from_static("structured-v1"))
        .body(json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "service_info", "arguments": {}}}).to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(leg.status(), 200);
    assert!(leg.headers().get(MCP_RESULT_FORMAT_HEADER).is_none());
    let body: Value = serde_json::from_str(&leg.text().await.unwrap()).unwrap();
    assert!(
        body["result"]["content"].is_array() && body["result"]["structuredContent"].is_object()
    );
}

#[tokio::test]
async fn pg_registry_negotiated_vs_legacy_and_raw_inbox_parity() {
    let _g = bench_gate().read().await;
    if std::env::var_os("CHECKLIST_TEST_DATABASE_URL").is_none() {
        eprintln!("pg_e2e skipped: CHECKLIST_TEST_DATABASE_URL unset");
        return;
    }
    let fixture = Fixture::new().await;
    let server = start_pg_server(&fixture).await;
    let clients = Clients::new(&Trust::PemRoots(server.ca_pem.as_bytes()), true).unwrap();
    let mcp_url = format!("{}/mcp", server.origin);
    let token = enroll_worker_token(&fixture).await;

    for tool in ["service_info", "session_inbox"] {
        let negotiated = post(
            clients.pooled.post(&mcp_url).bearer_auth(&token),
            &json!(1),
            "tools/call",
            &json!({"name": tool, "arguments": {}}),
            Duration::from_secs(10),
            None,
        )
        .await
        .unwrap();
        let legacy = post_modern_without_header(&clients, &mcp_url, &token, tool).await;
        assert_eq!(negotiated["result"]["isError"], false);
        assert_eq!(
            negotiated["result"]["structuredContent"],
            legacy["result"]["structuredContent"]
        );
        assert_eq!(negotiated["result"]["content"], legacy["result"]["content"]);
    }
    verify_legacy_2025_session(&clients, &mcp_url, &token).await;
}
