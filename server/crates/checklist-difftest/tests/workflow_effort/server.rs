use super::{client::AgentClient, metrics::HttpClasses, s3_stub::ObjectStack};
use crate::identity_fixture::RECOVERY_TEST_KEY;
use axum::{
    Json,
    body::{Body, to_bytes},
    extract::{Request, State},
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use axum_server::tls_rustls::RustlsConfig;
use checklist_api_registry::registry::{BOUNDED_RAW_BYTES, Config, ObjectServices, Registry};
use checklist_client::{commands::Server, transport::Trust};
use checklist_domain::identity::Origin;
use checklist_store_core::Identity;
use checklist_store_identity::Credentials;
use checklist_store_runtime::{Store, identity::IdentityService};
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair};
use reqwest::Client;
use serde_json::Value;
use sqlx::PgPool;
use std::{
    net::TcpListener,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{sync::Semaphore, task::JoinHandle};

const MAX_WIRE_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Default)]
pub(super) struct MetricsSink {
    inner: Arc<Mutex<HttpWindow>>,
}

#[derive(Clone, Default)]
pub(super) struct HttpWindow {
    pub(super) classes: HttpClasses,
    pub(super) tools_list_calls: u64,
    pub(super) request_bytes: u64,
    pub(super) response_wire_bytes: u64,
    pub(super) service_us: u64,
}

impl MetricsSink {
    pub(super) fn reset(&self) {
        *self.inner.lock().expect("metrics lock") = HttpWindow::default();
    }

    pub(super) fn snapshot(&self) -> HttpWindow {
        self.inner.lock().expect("metrics lock").clone()
    }

    fn record(&self, path: &str, is_tools_list: bool, req_b: u64, resp_b: u64, service_us: u64) {
        let mut guard = self.inner.lock().expect("metrics lock");
        match classify_path(path) {
            "mcp" => guard.classes.mcp += 1,
            "command_admission" => guard.classes.command_admission += 1,
            "object_upload" => guard.classes.object_upload += 1,
            _ => guard.classes.other += 1,
        }
        if is_tools_list {
            guard.tools_list_calls += 1;
        }
        guard.request_bytes += req_b;
        guard.response_wire_bytes += resp_b;
        guard.service_us += service_us;
    }
}

fn classify_path(path: &str) -> &'static str {
    if path == "/mcp" {
        "mcp"
    } else if path == "/v1/command-admissions" {
        "command_admission"
    } else if path.contains("/uploads") {
        "object_upload"
    } else {
        "other"
    }
}

async fn record_http(State(sink): State<MetricsSink>, req: Request, next: Next) -> Response {
    let path = req.uri().path().to_owned();
    let is_list = req
        .headers()
        .get("mcp-method")
        .and_then(|v| v.to_str().ok())
        == Some("tools/list");
    let (parts, body) = req.into_parts();
    let req_bytes = to_bytes(body, MAX_WIRE_BYTES).await.expect("read req body");
    let req_len = req_bytes.len() as u64;
    let forwarded = Request::from_parts(parts, Body::from(req_bytes));

    let started = Instant::now();
    let resp = next.run(forwarded).await;
    let (resp_parts, resp_body) = resp.into_parts();
    let resp_bytes = to_bytes(resp_body, MAX_WIRE_BYTES)
        .await
        .expect("read resp body");
    let service_us = started.elapsed().as_micros() as u64;
    let resp_len = resp_bytes.len() as u64;

    sink.record(&path, is_list, req_len, resp_len, service_us);
    Response::from_parts(resp_parts, Body::from(resp_bytes))
}

pub(super) struct HarnessServer {
    pub(super) origin: String,
    client_server: Server,
    pub(super) edge_client: Client,
    sink: MetricsSink,
    pool: PgPool,
    pub(super) identity: Arc<IdentityService>,
    _objects: ObjectStack,
    task: JoinHandle<()>,
}

impl Drop for HarnessServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl HarnessServer {
    pub(super) async fn start(pool: PgPool, store: Arc<Store>, identity: Identity) -> Self {
        let (ca_pem, tls) = generate_tls_bundle().await;
        let objects = ObjectStack::start(&pool, identity, &tls).await;
        let socket = TcpListener::bind("127.0.0.1:0").expect("bind HTTPS API");
        let origin = format!("https://localhost:{}", socket.local_addr().unwrap().port());
        let (identity_svc, _) = IdentityService::new(
            store.clone(),
            Origin::parse(&origin).expect("identity origin"),
            RECOVERY_TEST_KEY,
            1,
        )
        .expect("identity service");
        let identity_svc = Arc::new(identity_svc);
        let sink = MetricsSink::default();

        let registry = build_registry(pool.clone(), store, identity_svc.clone(), &origin, &objects);
        let routes = registry.routers();
        let app = registry
            .protect_mcp(routes.mcp)
            .merge(routes.ordinary)
            .merge(routes.streams)
            .layer(axum::Extension(Arc::new(Semaphore::new(BOUNDED_RAW_BYTES))))
            .layer(middleware::from_fn_with_state(sink.clone(), record_http));
        let task = tokio::spawn(async move {
            let _ = axum_server::from_tcp_rustls(socket, tls)
                .expect("tls listener")
                .serve(app.into_make_service())
                .await;
        });

        let client_server =
            Server::new(&origin, Trust::PemRoots(ca_pem.as_bytes())).expect("client HTTPS server");
        Self {
            origin,
            client_server,
            edge_client: build_edge_client(&ca_pem),
            sink,
            pool,
            identity: identity_svc,
            _objects: objects,
            task,
        }
    }

    pub(super) fn agent_creds(&self, role: &'static str, creds: &Credentials) -> AgentClient {
        let session = self
            .client_server
            .session(&self.origin, &creds.access_token)
            .expect("agent MCP session");
        AgentClient::new(
            role,
            creds,
            self.origin.clone(),
            session,
            self.sink.clone(),
            (self.edge_client.clone(), self.pool.clone()),
        )
    }
}

fn build_registry(
    pool: PgPool,
    store: Arc<Store>,
    identity: Arc<IdentityService>,
    origin: &str,
    objects: &ObjectStack,
) -> Registry {
    let config = Config {
        pool,
        store,
        identity,
        verifier: *RECOVERY_TEST_KEY,
        cursor_key: [73; 32],
        key_version: 1,
        origin: Origin::parse(origin).expect("API origin"),
        transfer_origin: Some(objects.transfer_origin.clone()),
        objects: Some(ObjectServices {
            objects: objects.services.objects.clone(),
            media: objects.services.media.clone(),
            maintenance: objects.services.maintenance.clone(),
        }),
    };
    let wakes = tokio::sync::watch::channel(()).1;
    Registry::new(
        config,
        wakes,
        |_, value| Json(value).into_response(),
        |_, bytes| {
            (
                [(axum::http::header::CONTENT_TYPE, "application/json")],
                bytes.to_owned(),
            )
                .into_response()
        },
        |extensions, bytes| {
            extensions
                .get::<Arc<Semaphore>>()?
                .clone()
                .try_acquire_many_owned(bytes.try_into().ok()?)
                .ok()
        },
    )
}

async fn generate_tls_bundle() -> (String, RustlsConfig) {
    let mut ca_params = CertificateParams::default();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca_key = KeyPair::generate().expect("CA key");
    let ca = CertifiedIssuer::self_signed(ca_params, ca_key).expect("self-signed CA");
    let leaf_key = KeyPair::generate().expect("leaf key");
    let leaf = CertificateParams::new(vec!["localhost".to_owned()])
        .expect("leaf cert params")
        .signed_by(&leaf_key, &ca)
        .expect("signed leaf cert");
    let tls = RustlsConfig::from_pem(
        leaf.pem().into_bytes(),
        leaf_key.serialize_pem().into_bytes(),
    )
    .await
    .expect("rustls config");
    (ca.pem(), tls)
}

fn build_edge_client(ca_pem: &str) -> Client {
    Client::builder()
        .no_proxy()
        .http1_only()
        .redirect(reqwest::redirect::Policy::none())
        .add_root_certificate(reqwest::Certificate::from_pem(ca_pem.as_bytes()).expect("CA cert"))
        .timeout(Duration::from_secs(15))
        .build()
        .expect("edge reqwest client")
}

pub(super) fn json_bytes(value: &Value) -> u64 {
    serde_json::to_vec(value).expect("serialize JSON").len() as u64
}
