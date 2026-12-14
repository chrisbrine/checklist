//! Shared HTTPS + PostgreSQL MCP harness for CL-636 error-recovery tests.

use crate::identity_fixture::{
    Fixture, Key, OTHER_PROJECT, PROJECT, machine_approval, native_binding,
};
use axum::{
    Extension, Json,
    body::Body,
    http::{Extensions, StatusCode, header},
    response::{IntoResponse, Response},
};
use checklist_api_registry::registry::{Config, Registry};
use checklist_client::{
    commands::{Server, mcp::Mcp, mcp::PROTOCOL},
    transport::Trust,
};
use checklist_domain::identity::{KeyPurpose, Origin, Permission};
use checklist_store_identity::Credentials;
use rcgen::{
    BasicConstraints, CertificateParams, CertifiedIssuer, ExtendedKeyUsagePurpose, IsCa, KeyPair,
};
use reqwest::Client;
use serde_json::{Value, json};
use std::{
    io,
    net::TcpListener,
    sync::{
        Arc,
        atomic::{AtomicU16, AtomicUsize, Ordering},
    },
};
use tokio::task::JoinHandle;

pub(crate) const TASK: &str = "recovery-task";
pub(crate) const FOREIGN_TASK: &str = "foreign-secret-task-999";
const WORKER_CAPS: &[&str] = &[
    "service_info",
    "project_list",
    "project_resolve",
    "task_list",
    "task_context",
    "task_create",
    "task_edit",
    "work_claim",
    "work_takeover",
    "work_checkpoint",
    "work_release",
    "message_send",
    "command_status",
    "operation_get",
    "operation_wait",
    "backup_create",
    "backup_incomplete_preview",
];
const OBSERVER_CAPS: &[&str] = &["service_info", "project_list", "task_list", "task_context"];

#[derive(Default)]
struct Faults {
    raw_status: AtomicU16,
    drop_replies: AtomicUsize,
}

pub(crate) struct RecoveryEnv {
    pub(crate) fixture: Fixture,
    pub(crate) worker_a: Credentials,
    pub(crate) worker_b: Credentials,
    pub(crate) observer: Credentials,
    origin: String,
    roots: String,
    http: Client,
    faults: Arc<Faults>,
    server: JoinHandle<()>,
}

impl Drop for RecoveryEnv {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl RecoveryEnv {
    pub(crate) async fn new() -> Self {
        let fixture = Fixture::new().await;
        seed_projects(&fixture).await;
        let (worker_a, worker_b, observer) = enroll_sessions(&fixture).await;
        let faults = Arc::new(Faults::default());
        let (origin, roots, server) = spawn_tls(&fixture, faults.clone()).await;
        let cert = reqwest::Certificate::from_pem(roots.as_bytes()).unwrap();
        let http = Client::builder()
            .no_proxy()
            .add_root_certificate(cert)
            .build()
            .unwrap();
        Self {
            fixture,
            worker_a,
            worker_b,
            observer,
            origin,
            roots,
            http,
            faults,
            server,
        }
    }

    pub(crate) fn mcp_client(&self, caller: &Credentials) -> Mcp {
        let server = Server::new(&self.origin, Trust::PemRoots(self.roots.as_bytes())).unwrap();
        let session = server.session(&self.origin, &caller.access_token).unwrap();
        Mcp::new(session)
    }

    pub(crate) async fn call(&self, mcp: &mut Mcp, name: &str, args: Value) -> Value {
        let req = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {"name": name, "arguments": args}
        });
        let reply = mcp.exchange(req).await;
        assert_eq!(reply["jsonrpc"], "2.0", "{reply}");
        assert!(reply.get("error").is_none(), "protocol error: {reply}");
        reply["result"].clone()
    }

    pub(crate) async fn direct_call(
        &self,
        caller: &Credentials,
        name: &str,
        args: Value,
        meta: Value,
    ) -> Value {
        let mut params = json!({"name": name, "arguments": args});
        for (k, v) in meta.as_object().into_iter().flatten() {
            params["_meta"][k] = v.clone();
        }
        params["_meta"]["io.modelcontextprotocol/protocolVersion"] = json!(PROTOCOL);
        params["_meta"]["io.modelcontextprotocol/clientInfo"] =
            json!({"name": "cl636-test", "version": "1"});
        params["_meta"]["io.modelcontextprotocol/clientCapabilities"] = json!({});
        let body = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": params});
        let resp = self
            .http
            .post(format!("{}/mcp", self.origin))
            .bearer_auth(&caller.access_token)
            .header("Mcp-Protocol-Version", PROTOCOL)
            .header("Mcp-Method", "tools/call")
            .header("Mcp-Name", name)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ACCEPT, "application/json, text/event-stream")
            .body(body.to_string())
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let reply: Value = serde_json::from_str(&resp.text().await.unwrap()).unwrap();
        assert!(reply.get("error").is_none(), "protocol error: {reply}");
        reply["result"].clone()
    }

    pub(crate) async fn direct_edit(&self, cmd: &str, proof: &str, rev: i64, title: &str) -> Value {
        let args = json!({
            "command_id": cmd,
            "project_id": PROJECT,
            "task_id": TASK,
            "expected_revision": rev,
            "patch": {"title": title}
        });
        self.direct_call(
            &self.worker_a,
            "task_edit",
            args,
            json!({"checklist/command-admission": proof}),
        )
        .await
    }

    pub(crate) async fn mint_admission(&self, caller: &Credentials) -> (String, String) {
        let resp = self
            .http
            .post(format!("{}/v1/command-admissions", self.origin))
            .bearer_auth(&caller.access_token)
            .header(header::CONTENT_TYPE, "application/json")
            .body("{}")
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body: Value = serde_json::from_str(&resp.text().await.unwrap()).unwrap();
        (
            body["command_id"].as_str().unwrap().to_owned(),
            body["command_admission"].as_str().unwrap().to_owned(),
        )
    }

    pub(crate) fn next_raw_status(&self, code: u16) {
        self.faults.raw_status.store(code, Ordering::SeqCst);
    }

    pub(crate) fn drop_next_replies(&self, count: usize) {
        self.faults.drop_replies.store(count, Ordering::SeqCst);
    }

    pub(crate) async fn ticket_revision(&self, task: &str) -> i64 {
        sqlx::query_scalar("SELECT revision FROM checklist.tickets WHERE project_id=$1 AND id=$2")
            .bind(PROJECT)
            .bind(task)
            .fetch_one(&self.fixture.pool)
            .await
            .unwrap()
    }

    pub(crate) async fn command_count(&self, method: &str) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM checklist.commands WHERE method=$1")
            .bind(method)
            .fetch_one(&self.fixture.pool)
            .await
            .unwrap()
    }

    pub(crate) async fn attempt_count(&self, task: &str) -> i64 {
        sqlx::query_scalar(
            "SELECT count(*) FROM checklist.attempts WHERE project_id=$1 AND task_id=$2",
        )
        .bind(PROJECT)
        .bind(task)
        .fetch_one(&self.fixture.pool)
        .await
        .unwrap()
    }

    pub(crate) async fn operation_count(&self, method: &str) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM checklist.operations WHERE method=$1")
            .bind(method)
            .fetch_one(&self.fixture.pool)
            .await
            .unwrap()
    }
}

pub(crate) fn assert_no_leaks(result: &Value, forbidden: &[&str]) {
    let structured = result["structuredContent"].to_string();
    let text = result["content"][0]["text"].as_str().unwrap_or_default();
    for secret in forbidden {
        assert!(
            !structured.contains(secret),
            "structuredContent leaked {secret:?}: {structured}"
        );
        assert!(
            !text.contains(secret),
            "content text leaked {secret:?}: {text}"
        );
    }
}

pub(crate) fn assert_server_text_synced(result: &Value) {
    let expected = result["structuredContent"].to_string();
    assert_eq!(result["content"][0]["text"], expected);
}

pub(crate) fn assert_recovery(
    data: &Value,
    code: &str,
    outcome: &str,
    policy: &str,
    next_tool: &str,
) {
    assert_eq!(data["error"]["code"], code, "{data}");
    assert_eq!(data["write_outcome"], outcome, "{data}");
    assert_eq!(data["recovery"]["code"], code, "{data}");
    assert_eq!(data["recovery"]["write_outcome"], outcome, "{data}");
    assert_eq!(data["recovery"]["retry"]["intent_policy"], policy, "{data}");
    assert_eq!(data["recovery"]["next_action"]["tool"], next_tool, "{data}");
}

async fn seed_projects(fixture: &Fixture) {
    fixture.store.prepare_event_window().await.unwrap();
    sqlx::query("INSERT INTO checklist.reservation_storage(id) VALUES('fixture-namespace')")
        .execute(&fixture.pool)
        .await
        .unwrap();
    for (project, task) in [(PROJECT, TASK), (OTHER_PROJECT, FOREIGN_TASK)] {
        for sql in [
            "INSERT INTO checklist.project_work_fences(project_id) VALUES($1)",
            "UPDATE checklist.projects SET agent_rule_changes='allowed' WHERE id=$1",
            "INSERT INTO checklist.epics(project_id,id,key,revision,name) VALUES($1,'epic','ID-E1',1,'Recovery Epic')",
            "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
             SELECT $1,name,1,name,name,position FROM unnest(ARRAY['queued','active','review','blocked','done']) WITH ORDINALITY s(name,position)",
        ] {
            sqlx::query(sql).bind(project).execute(&fixture.pool).await.unwrap();
        }
        sqlx::query(
            "INSERT INTO checklist.tickets
             (project_id,id,key,revision,epic_id,status_id,title,brief,kind,priority,readiness)
             VALUES($1,$2,'ID-1',1,'epic','queued','Recovery Ticket','Recovery brief','work','normal','ready')",
        )
        .bind(project)
        .bind(task)
        .execute(&fixture.pool)
        .await
        .unwrap();
    }
}

async fn enroll_sessions(fixture: &Fixture) -> (Credentials, Credentials, Credentials) {
    let key = Key::new();
    let mut approval = machine_approval(Permission::Write);
    approval.workspaces[0].capabilities = WORKER_CAPS.iter().map(|s| (*s).to_owned()).collect();
    let machine = fixture
        .enroll_machine_target(
            &key,
            key.target("recovery-machine", KeyPurpose::MachineAttestation),
            approval,
        )
        .await;
    let mut binding = native_binding();
    binding.capabilities = WORKER_CAPS.iter().map(|s| (*s).to_owned()).collect();
    binding.conversation = "recovery-worker-a".into();
    let worker_a = fixture.agent(&key, &machine, &binding).await;
    binding.conversation = "recovery-worker-b".into();
    let worker_b = fixture.agent(&key, &machine, &binding).await;
    let mut read_binding = native_binding();
    read_binding.capabilities = OBSERVER_CAPS.iter().map(|s| (*s).to_owned()).collect();
    read_binding.conversation = "recovery-observer".into();
    let observer = fixture.agent(&key, &machine, &read_binding).await;
    (worker_a, worker_b, observer)
}

fn localhost_tls_materials() -> (String, Vec<u8>, Vec<u8>) {
    let ca_key = KeyPair::generate().unwrap();
    let mut ca_params = CertificateParams::default();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let issuer = CertifiedIssuer::self_signed(ca_params, ca_key).unwrap();
    let leaf_key = KeyPair::generate().unwrap();
    let mut leaf_params = CertificateParams::new(vec!["localhost".to_owned()]).unwrap();
    leaf_params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let leaf = leaf_params.signed_by(&leaf_key, &issuer).unwrap();
    (
        issuer.pem(),
        leaf.pem().into_bytes(),
        leaf_key.serialize_pem().into_bytes(),
    )
}

async fn spawn_tls(fixture: &Fixture, faults: Arc<Faults>) -> (String, String, JoinHandle<()>) {
    let (ca_pem, leaf_pem, leaf_key_pem) = localhost_tls_materials();
    let tls = axum_server::tls_rustls::RustlsConfig::from_pem(leaf_pem, leaf_key_pem)
        .await
        .unwrap();
    let socket = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("https://localhost:{}", socket.local_addr().unwrap().port());
    let (_, wakes) = tokio::sync::watch::channel(());
    let config = Config {
        objects: None,
        transfer_origin: None,
        origin: Origin::parse(&origin).unwrap(),
        key_version: 1,
        cursor_key: [77; 32],
        verifier: [42; 32],
        identity: fixture.service.clone(),
        store: fixture.store.clone(),
        pool: fixture.pool.clone(),
    };
    let registry = Registry::new(
        config,
        wakes,
        |_, v| Json(v.clone()).into_response(),
        raw_response,
        |_, _| None,
    );
    let routers = registry.routers();
    let app = routers.ordinary.merge(routers.mcp).layer(Extension(faults));
    let task = tokio::spawn(async move {
        axum_server::from_tcp_rustls(socket, tls)
            .unwrap()
            .serve(app.into_make_service())
            .await
            .unwrap();
    });
    (origin, ca_pem, task)
}

fn raw_response(ext: &Extensions, body: &str) -> Response {
    let Some(faults) = ext.get::<Arc<Faults>>() else {
        return json_ok(body);
    };
    let status = faults.raw_status.swap(0, Ordering::SeqCst);
    if status != 0 {
        return StatusCode::from_u16(status).unwrap().into_response();
    }
    let dropped = faults
        .drop_replies
        .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
        .is_ok();
    if dropped {
        return dropped_reply();
    }
    json_ok(body)
}

fn json_ok(body: &str) -> Response {
    (
        [(header::CONTENT_TYPE, "application/json")],
        body.to_owned(),
    )
        .into_response()
}

fn dropped_reply() -> Response {
    let stream = futures_util::stream::once(async {
        Err::<String, _>(io::Error::other("injected reply drop after commit"))
    });
    Response::builder()
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from_stream(stream))
        .unwrap()
}
