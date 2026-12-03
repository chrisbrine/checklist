use axum::{
    Router,
    body::Bytes,
    extract::Extension,
    http::{StatusCode, header},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use checklist_api::base::limits::{DOCUMENT_FRAME_BYTES, KIB, ORDINARY_OUTPUT_BYTES};
use checklist_server::base::framing::FrameBudget;
use futures_util::{StreamExt, stream};
use std::{convert::Infallible, net::SocketAddr, process, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[path = "server_base/memory.rs"]
mod memory;
#[path = "server_base/plaintext_output.rs"]
mod plaintext_output;
#[path = "server_base/process_files.rs"]
mod process_files;
#[path = "server_base/tls_settings.rs"]
mod tls_settings;

use process_files::ProcessFiles;

#[cfg(target_os = "linux")]
#[global_allocator]
static ALLOCATOR: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

const CHUNK: usize = 16 * KIB;
static BLOCK: [u8; CHUNK] = [b'x'; CHUNK];
static OVERLONG_OUTPUT: [u8; ORDINARY_OUTPUT_BYTES + 1] = [b'x'; ORDINARY_OUTPUT_BYTES + 1];

#[tokio::test]
async fn client_requires_the_configured_ca_and_endpoint_name_and_refuses_redirects() {
    use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair};

    let mut ca = CertificateParams::default();
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca = CertifiedIssuer::self_signed(ca, KeyPair::generate().unwrap()).unwrap();
    let roots = ca.pem();
    let key = KeyPair::generate().unwrap();
    let cert = CertificateParams::new(vec!["localhost".into()])
        .unwrap()
        .signed_by(&key, &ca)
        .unwrap();
    let tls = axum_server::tls_rustls::RustlsConfig::from_pem(
        cert.pem().into_bytes(),
        key.serialize_pem().into_bytes(),
    )
    .await
    .unwrap();
    let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = socket.local_addr().unwrap();
    let router = Router::new()
        .route("/healthz", get(|| async { StatusCode::OK }))
        .route(
            "/redirect/healthz",
            get(|| async { Redirect::temporary("/healthz") }),
        );
    let fixture = tokio::spawn(
        axum_server::from_tcp_rustls(socket, tls)
            .unwrap()
            .serve(router.into_make_service()),
    );

    check_tls_health(addr, &roots).await;
    fixture.abort();
}

async fn check_tls_health(addr: SocketAddr, roots: &str) {
    use checklist_client::transport::{Endpoint, Trust};
    let valid = format!("https://localhost:{}", addr.port());
    let wrong_name = format!("https://{addr}");
    let trust = || Trust::PemRoots(roots.as_bytes());
    Endpoint::new(&valid, trust())
        .unwrap()
        .check_health()
        .await
        .unwrap();
    assert!(
        Endpoint::new(&valid, Trust::Platform)
            .unwrap()
            .check_health()
            .await
            .is_err()
    );
    assert!(
        Endpoint::new(&wrong_name, trust())
            .unwrap()
            .check_health()
            .await
            .is_err()
    );
    assert!(
        Endpoint::new(&format!("{valid}/redirect"), trust())
            .unwrap()
            .check_health()
            .await
            .unwrap_err()
            .contains("307")
    );
}

#[tokio::test]
async fn liveness_and_operator_ingress_are_separate_during_dependency_failure() {
    let client_socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let operator_socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let stopped_postgres = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let stopped_s3 = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let postgres_addr = stopped_postgres.local_addr().unwrap();
    let s3_addr = stopped_s3.local_addr().unwrap();
    let stalled = tokio::spawn(async move {
        // Accept TCP connections without sending response bytes.
        let (pg, objects) = tokio::join!(stopped_postgres.accept(), stopped_s3.accept());
        let _streams = (pg.unwrap(), objects.unwrap());
        std::future::pending::<()>().await;
    });
    let client_addr = client_socket.local_addr().unwrap();
    let operator_addr = operator_socket.local_addr().unwrap();
    drop((client_socket, operator_socket));
    let mut server = ServerTestChild::start(client_addr, operator_addr, postgres_addr, s3_addr);
    let client_url = format!("http://{client_addr}");
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    server.wait_live(&client_url).await;

    check_operator_ingress(&client, client_addr, operator_addr).await;
    stalled.abort();
}

async fn check_operator_ingress(
    client: &reqwest::Client,
    client_addr: SocketAddr,
    operator_addr: SocketAddr,
) {
    let client_url = format!("http://{client_addr}");
    let operator_url = format!("http://{operator_addr}");
    for path in ["/health/ready", "/readyz", "/metrics", "/health/%72eady"] {
        let result = client
            .get(format!("{client_url}{path}"))
            .header("X-Forwarded-For", "127.0.0.1")
            .header("X-Forwarded-Host", operator_addr.to_string())
            .send()
            .await
            .unwrap();
        assert_eq!(result.status(), StatusCode::NOT_FOUND, "{path}");
    }
    assert_eq!(
        client
            .head(format!("{client_url}/healthz"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::METHOD_NOT_ALLOWED
    );
    let refused = client
        .get(format!("{operator_url}/readyz"))
        .header(header::HOST, client_addr.to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), StatusCode::MISDIRECTED_REQUEST);

    check_readiness_and_metrics(client, &client_url, &operator_url).await;
}

async fn check_readiness_and_metrics(
    client: &reqwest::Client,
    client_url: &str,
    operator_url: &str,
) {
    let readiness = client.get(format!("{operator_url}/health/ready")).send();
    let liveness = client.get(format!("{client_url}/health/live")).send();
    let (readiness, liveness) = tokio::join!(readiness, liveness);
    assert_eq!(liveness.unwrap().status(), StatusCode::OK);
    let readiness = readiness.unwrap();
    assert_eq!(readiness.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(readiness.headers()[header::CACHE_CONTROL], "no-store");
    assert_eq!(
        readiness.text().await.unwrap(),
        r#"{"status":"unavailable","reason":"postgres_and_object_store_unavailable"}"#
    );
    let metrics = client
        .get(format!("{operator_url}/metrics"))
        .send()
        .await
        .unwrap();
    assert_eq!(metrics.status(), StatusCode::OK);
    assert!(
        metrics.text().await.unwrap().contains(
            "checklist_health_requests_total{probe=\"ready\",outcome=\"unavailable\"} 1\n"
        )
    );
}

#[tokio::test]
async fn stalled_operator_connections_release_capacity() {
    let client_socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let operator_socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let unavailable = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let client_addr = client_socket.local_addr().unwrap();
    let operator_addr = operator_socket.local_addr().unwrap();
    drop((client_socket, operator_socket));
    let dep = unavailable.local_addr().unwrap();
    let mut server = ServerTestChild::start(client_addr, operator_addr, dep, dep);
    let client_url = format!("http://{client_addr}");
    server.wait_live(&client_url).await;

    let mut kept = tokio::net::TcpStream::connect(operator_addr).await.unwrap();
    kept.write_all(format!("HEAD /metrics HTTP/1.1\r\nHost: {operator_addr}\r\n\r\n").as_bytes())
        .await
        .unwrap();
    let mut response_header = Vec::new();
    tokio::time::timeout(Duration::from_secs(2), async {
        while !response_header.ends_with(b"\r\n\r\n") {
            assert!(response_header.len() < 4096);
            response_header.push(kept.read_u8().await.unwrap());
        }
    })
    .await
    .unwrap();
    assert!(response_header.starts_with(b"HTTP/1.1 405"));
    kept.write_all(b"GET /metrics HTTP/1.1\r\nHost:")
        .await
        .unwrap();
    let mut stalled = vec![kept];
    for _ in 1..8 {
        let mut peer = tokio::net::TcpStream::connect(operator_addr).await.unwrap();
        peer.write_all(b"GET /metrics HTTP/1.1\r\nHost:")
            .await
            .unwrap();
        stalled.push(peer);
    }
    check_stalled_operator_peers(stalled, &client_url, operator_addr).await;
    server.stop().await;
}

async fn check_stalled_operator_peers(
    stalled: Vec<tokio::net::TcpStream>,
    client_url: &str,
    operator_addr: SocketAddr,
) {
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let liveness = tokio::time::timeout(
        Duration::from_secs(2),
        client.get(format!("{client_url}/healthz")).send(),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(liveness.status(), StatusCode::OK);
    let metrics = client
        .get(format!("http://{operator_addr}/metrics"))
        .send()
        .await
        .unwrap();
    assert_eq!(metrics.status(), StatusCode::OK);
    for mut peer in stalled {
        let mut result = Vec::new();
        let read = tokio::time::timeout(Duration::from_secs(1), peer.read_to_end(&mut result))
            .await
            .expect("stalled socket closed");
        assert!(read.is_err() || result.is_empty() || result.starts_with(b"HTTP/1.1 408"));
    }
}

#[tokio::test]
async fn measures_ingress_memory_with_four_stalled_network_peers() {
    tokio::time::timeout(Duration::from_secs(12), measure_ingress_memory())
        .await
        .expect("bounded network load");
}

async fn measure_ingress_memory() {
    let client_socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let operator_socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let unavailable_dep = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let client_addr = client_socket.local_addr().unwrap();
    let operator_addr = operator_socket.local_addr().unwrap();
    let unavailable = unavailable_dep.local_addr().unwrap();
    drop((client_socket, operator_socket));
    let files = ProcessFiles::new();
    let certificate = tls_settings::Certificate::new();
    let mut command = ServerTestChild::command(false);
    files.configure(
        &mut command,
        client_addr,
        operator_addr,
        unavailable,
        unavailable,
    );
    certificate.configure(&files, &mut command, client_addr);
    command.env("CHECKLIST_TEST_SERVER_BASE_CHILD", "1");
    let mut server = ServerTestChild(command.spawn().unwrap());
    let url = format!("https://localhost:{}", client_addr.port());
    let endpoint = checklist_client::transport::Endpoint::new(
        &url,
        checklist_client::transport::Trust::PemRoots(certificate.ca.as_bytes()),
    )
    .unwrap();
    server.wait_endpoint(&endpoint).await;
    let pid = server.0.id();
    let client = reqwest::Client::builder()
        .no_proxy()
        .http1_only()
        .tls_certs_only(reqwest::Certificate::from_pem_bundle(certificate.ca.as_bytes()).unwrap())
        .build()
        .unwrap();
    check_stalled_uploads(pid, &url, &client).await;
    server.stop().await;
}

async fn check_stalled_uploads(pid: u32, url: &str, client: &reqwest::Client) {
    let idle = memory::sample(pid).await;
    let idle_sender = memory::sample(process::id()).await;

    let mut uploads = Vec::new();
    let (sent, mut received) = tokio::sync::mpsc::channel(4);
    for _ in 0..4 {
        let chunks = stream::iter(
            (0..DOCUMENT_FRAME_BYTES / CHUNK)
                .map(|_| Ok::<_, Infallible>(Bytes::from_static(&BLOCK))),
        );
        let notify = sent.clone();
        let pending = stream::once(async move {
            notify.send(()).await.unwrap();
            std::future::pending().await
        });
        let request = client
            .post(format!("{url}/fixture/frame"))
            .body(reqwest::Body::wrap_stream(chunks.chain(pending)));
        uploads.push(tokio::spawn(request.send()));
    }
    for _ in 0..4 {
        received.recv().await.unwrap();
    }
    let fifth = client
        .post(format!("{url}/fixture/frame"))
        .timeout(Duration::from_secs(2))
        .body("null")
        .send()
        .await
        .unwrap();
    assert_eq!(fifth.status(), StatusCode::TOO_MANY_REQUESTS);

    let (loaded, loaded_sender) = tokio::join!(memory::sample(pid), memory::sample(process::id()));
    println!("server: idle {idle}; four stalled 8 MiB HTTPS frames {loaded}");
    println!("sender: idle {idle_sender}; four stalled 8 MiB HTTPS frames {loaded_sender}");
    assert!(
        loaded.rss_kib >= idle.rss_kib + 24 * 1024,
        "frames reached memory"
    );
    assert!(loaded.rss_kib < 256 * 1024, "server RSS exceeded 256 MiB");
    for upload in uploads {
        upload.abort();
    }
}

// The same process wiring as the shipping binary, with an isolated environment.
#[tokio::test]
#[ignore = "launched by the server base process test"]
async fn server_entry() {
    if std::env::var_os("CHECKLIST_TEST_SERVER_BASE_CHILD").is_none() {
        return;
    }
    if std::env::var_os("CHECKLIST_TEST_SERVER_PRODUCTION_ENTRY").is_some() {
        if let Err(error) = checklist_server::base::run().await {
            eprintln!("{error}");
            process::exit(1);
        }
        return;
    }
    let application = Router::new()
        .route(
            "/fixture/project",
            post(fixture_projection::<ORDINARY_OUTPUT_BYTES>),
        )
        .route(
            "/fixture/unbudgeted",
            post(|| async { Bytes::from_static(&OVERLONG_OUTPUT) }),
        )
        .route(
            "/fixture/overflow",
            post(fixture_projection::<{ ORDINARY_OUTPUT_BYTES + 1 }>),
        )
        .route("/fixture/empty", post(|| async { StatusCode::NO_CONTENT }));
    let documents =
        Router::new().route("/fixture/frame", post(|| async { StatusCode::NO_CONTENT }));
    checklist_server::base::run_with_routes(application, documents)
        .await
        .unwrap();
}

async fn fixture_projection<const SIZE: usize>(
    Extension(budget): Extension<FrameBudget>,
) -> Response {
    match budget.project(|output| output.write_all(&OVERLONG_OUTPUT[..SIZE])) {
        Ok(output) => output.into_response(),
        Err(error) => error.status().into_response(),
    }
}

struct ServerTestChild(process::Child);

impl ServerTestChild {
    fn command(production: bool) -> process::Command {
        if production && let Some(binary) = std::env::var_os("CHECKLIST_SERVER_BASE_BINARY") {
            return process::Command::new(binary);
        }
        let mut command = process::Command::new(std::env::current_exe().unwrap());
        command.args(["--ignored", "--exact", "server_entry", "--nocapture"]);
        command
    }

    fn start(
        client: SocketAddr,
        operator: SocketAddr,
        postgres: SocketAddr,
        s3: SocketAddr,
    ) -> Self {
        let mut command = Self::command(false);
        ProcessFiles::new().configure(&mut command, client, operator, postgres, s3);
        command.env("CHECKLIST_TEST_SERVER_BASE_CHILD", "1");
        Self(command.spawn().unwrap())
    }

    async fn wait_live(&mut self, url: &str) {
        let endpoint = checklist_client::transport::Endpoint::new(
            url,
            checklist_client::transport::Trust::Platform,
        )
        .unwrap();
        self.wait_endpoint(&endpoint).await;
    }

    async fn wait_endpoint(&mut self, endpoint: &checklist_client::transport::Endpoint) {
        tokio::time::timeout(Duration::from_secs(5), self.poll_health(endpoint))
            .await
            .expect("server became live");
    }

    async fn poll_health(&mut self, endpoint: &checklist_client::transport::Endpoint) {
        loop {
            assert!(self.0.try_wait().unwrap().is_none(), "server exited");
            if endpoint.check_health().await.is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
    async fn stop(&mut self) {
        assert!(
            process::Command::new("kill")
                .args(["-TERM", &self.0.id().to_string()])
                .status()
                .unwrap()
                .success()
        );
        tokio::time::timeout(Duration::from_secs(6), self.poll_shutdown())
            .await
            .expect("server shut down");
    }

    async fn poll_shutdown(&mut self) {
        loop {
            if let Some(status) = self.0.try_wait().unwrap() {
                assert!(status.success(), "server shutdown failed");
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}
impl Drop for ServerTestChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[path = "server_base/framing.rs"]
mod framing;

#[tokio::test]
async fn rejects_encoding_and_declared_length_before_reading() {
    framing::rejects_encoding_and_declared_length_before_reading().await;
}

#[tokio::test]
async fn checks_total_frame_bytes_and_json_depth() {
    framing::checks_total_frame_bytes_and_json_depth().await;
}

#[tokio::test]
async fn frame_validation_and_typed_decode_agree_on_escaped_unicode() {
    framing::frame_validation_and_typed_decode_agree_on_escaped_unicode().await;
}

#[tokio::test]
async fn shared_decoded_bytes_exhaust_before_document_slots() {
    framing::shared_decoded_bytes_exhaust_before_document_slots().await;
}

#[test]
fn stored_parts_enforce_count_order_length_digest_and_decode_budget() {
    framing::stored_parts_enforce_count_order_length_digest_and_decode_budget();
}

#[tokio::test]
async fn production_router_bounds_projection_and_retains_queued_bytes() {
    framing::production_router_bounds_projection_and_retains_queued_bytes().await;
}

#[tokio::test]
async fn bounds_memory_while_peers_stall_and_releases_on_disconnect() {
    framing::bounds_memory_while_peers_stall_and_releases_on_disconnect().await;
}
