use crate::{
    attestation::approve_machine,
    identity_fixture::{Fixture, PROJECT, RECOVERY_TEST_KEY, native_binding},
};
use axum::{
    Json,
    http::Extensions,
    response::{IntoResponse, Response},
};
use axum_server::tls_rustls::RustlsConfig;
use checklist_api_registry::registry::{Config, Registry};
use checklist_client::{
    commands::{Server, mcp::Mcp},
    transport::Trust,
};
use checklist_domain::identity::Origin;
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair};
use serde_json::{Value, json};
use std::{
    net::TcpListener,
    sync::{Arc, OnceLock},
};
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore, watch},
    task::JoinHandle,
};
use uuid::Uuid;

#[cfg(target_os = "linux")]
#[path = "isolated.rs"]
mod isolated;

struct TestService {
    origin: String,
    ca: String,
    task: JoinHandle<()>,
}

impl Drop for TestService {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl TestService {
    async fn start(fixture: &Fixture) -> Self {
        let socket = TcpListener::bind("127.0.0.1:0").expect("disposable TLS endpoint");
        socket.set_nonblocking(true).unwrap();
        let origin = format!("https://{}", socket.local_addr().unwrap());
        let mut params = CertificateParams::default();
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let ca = CertifiedIssuer::self_signed(params, KeyPair::generate().unwrap()).unwrap();
        let key = KeyPair::generate().unwrap();
        let certificate = CertificateParams::new(vec!["127.0.0.1".into()])
            .unwrap()
            .signed_by(&key, &ca)
            .unwrap();
        let tls = RustlsConfig::from_pem(
            certificate.pem().into_bytes(),
            key.serialize_pem().into_bytes(),
        )
        .await
        .expect("fixture TLS keys");

        let (identity, _operator) = checklist_store_runtime::identity::IdentityService::new(
            fixture.store.clone(),
            Origin::parse(&origin).unwrap(),
            RECOVERY_TEST_KEY,
            1,
        )
        .expect("fixture HTTPS identity service");
        let config = Config {
            pool: fixture.pool.clone(),
            store: fixture.store.clone(),
            identity: Arc::new(identity),
            verifier: *RECOVERY_TEST_KEY,
            cursor_key: [18; 32],
            key_version: 1,
            origin: Origin::parse(&origin).unwrap(),
            transfer_origin: None,
            objects: None,
        };
        let (_wakes, events) = watch::channel(());
        let routes = Registry::new(config, events, respond, respond_raw, reserve).routers();
        let app = routes.ordinary.merge(routes.mcp);
        let task = tokio::spawn(async move {
            axum_server::from_tcp_rustls(socket, tls)
                .expect("use the fixture listener")
                .serve(app.into_make_service())
                .await
                .expect("serve fixture TLS");
        });
        Self {
            origin,
            ca: ca.pem(),
            task,
        }
    }
}

fn respond(_ext: &Extensions, value: &Value) -> Response {
    Json(value.clone()).into_response()
}

fn respond_raw(_ext: &Extensions, raw: String) -> Response {
    let value: Value = serde_json::from_str(&raw).expect("fixture raw response");
    Json(value).into_response()
}

fn reserve(_ext: &Extensions, size: usize) -> Option<OwnedSemaphorePermit> {
    static BUDGET: OnceLock<Arc<Semaphore>> = OnceLock::new();
    BUDGET
        .get_or_init(|| Arc::new(Semaphore::new(16 * 1024 * 1024)))
        .clone()
        .try_acquire_many_owned(u32::try_from(size).ok()?)
        .ok()
}

async fn seed_project(fixture: &Fixture) {
    let mut tx = fixture.pool.begin().await.unwrap();
    sqlx::query("INSERT INTO checklist.project_work_fences(project_id) VALUES($1)")
        .bind(PROJECT)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("INSERT INTO checklist.epics(project_id,id,key,revision,name) VALUES($1,'epic','ID-E1',1,'Synthetic')")
        .bind(PROJECT)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
        SELECT $1,name,1,name,name,ordinal FROM unnest(ARRAY['queued','active','review','blocked','done'])
        WITH ORDINALITY AS s(name,ordinal)")
        .bind(PROJECT)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    fixture.store.prepare_event_window().await.unwrap();
}

async fn seed_ticket(fixture: &Fixture) -> String {
    let id = Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness,kind,details)
        VALUES ($1,$2,$2,1,'epic','queued','Synthetic native claim','ready','question',
                '{\"acceptance_revision\":1,\"acceptance\":[]}')")
        .bind(PROJECT)
        .bind(&id)
        .execute(&fixture.pool)
        .await
        .unwrap();
    id
}

async fn call(client: &mut Mcp, name: &str, mut args: Value) -> Value {
    args["project_id"] = json!(PROJECT);
    let request = json!({"id":1,"jsonrpc":"2.0","method":"tools/call",
        "params":{"name":name,"arguments":args}});
    let response = client.exchange(request).await;
    assert_eq!(
        response["result"]["isError"], false,
        "synthetic {name} failed with code {}",
        response["result"]["structuredContent"]["error"]["code"]
    );
    let structured = &response["result"]["structuredContent"];
    tool_payload(structured).clone()
}

fn tool_payload(structured: &Value) -> &Value {
    structured.get("data").unwrap_or(structured)
}

#[checklist_test_pg::pg_test]
fn mcp_fixture_reads_context_and_command_receipts() {
    let context = json!({
        "target_manifest":{"evidence":{"source_capture":{"capture_id":"capture"}}},
    });
    let claim = json!({"id":"claim"});
    let receipt = json!({"command_id":"command","data":claim});

    assert_eq!(tool_payload(&context), &context);
    assert_eq!(tool_payload(&receipt), &claim);
}

#[tokio::test]
async fn attested_cli_scope_claims_over_mcp_and_submits_over_http() {
    let fixture = Fixture::new().await;
    seed_project(&fixture).await;
    let service = TestService::start(&fixture).await;
    let client = Server::new(&service.origin, Trust::PemRoots(service.ca.as_bytes())).unwrap();
    for provider in ["claude", "codex"] {
        let mut binding = native_binding();
        binding.provider = provider.to_owned();
        binding.binding_scope = format!("{provider}_cli");
        binding.workspace_id = format!("{provider}-synthetic-root");
        binding.conversation = Uuid::new_v4().to_string();
        binding.roles = ["worker".to_owned()].into();
        binding.capabilities = ["work_claim".into(), "work_submit".into()].into();
        let (attestor, machine) = approve_machine(&fixture, &binding).await;
        let worker = fixture.agent(&attestor, &machine, &binding).await;
        let session = client
            .session(&service.origin, &worker.access_token)
            .unwrap();
        let mut mcp = Mcp::new(session.clone());
        let id = seed_ticket(&fixture).await;
        let claim = call(
            &mut mcp,
            "work_claim",
            json!({"task_id":id,"expected_revision":1}),
        )
        .await;
        let submission = session.prepare("work_submit", json!({
            "project_id":PROJECT,
            "attempt_id":claim["id"], "claim_token":claim["claim_token"], "acceptance_revision":1,
            "evidence_manifest":{"kind":"decision","decision":{"text":"Synthetic decision"}},
        })).await.unwrap().send().await.unwrap();
        assert!(
            submission["data"]["manifest_id"].is_string(),
            "3D HTTP submit: {}",
            submission["error"]["code"]
                .as_str()
                .unwrap_or("missing manifest")
        );
        let state: String = sqlx::query_scalar(
            "SELECT status_id::text FROM checklist.tickets WHERE project_id=$1 AND id=$2",
        )
        .bind(PROJECT)
        .bind(&id)
        .fetch_one(&fixture.pool)
        .await
        .unwrap();
        assert_eq!(state, "review");
    }
}
