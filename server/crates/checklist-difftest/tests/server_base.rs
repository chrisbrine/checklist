use axum::{
    Router,
    body::{Body, Bytes},
    extract::Extension,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use checklist_api::base::limits::{
    DOCUMENT_FRAME_BYTES, JSON_DEPTH, KIB, ORDINARY_FRAME_BYTES, ORDINARY_OUTPUT_BYTES, PART_BYTES,
    STORED_ENVELOPE_BYTES, STORED_ENVELOPE_PARTS,
};
use checklist_server::base::framing::{FrameBudget, FrameError, FrameKind};
use checklist_server::base::parts::StoredParts;
use futures_util::{StreamExt, stream};
use std::{convert::Infallible, net::SocketAddr, process, sync::Arc, time::Duration};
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
    use checklist_client::transport::{Endpoint, Trust};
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
    fixture.abort();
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
    let operator_url = format!("http://{operator_addr}");
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    server.wait_live(&client_url).await;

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
    stalled.abort();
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
    server.stop().await;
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
    server.stop().await;
}

// The same process wiring as the shipping binary, with an isolated environment.
#[tokio::test]
#[ignore = "launched by the server base process test"]
async fn server_entry() {
    if std::env::var_os("CHECKLIST_TEST_SERVER_BASE_CHILD").is_some() {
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
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                assert!(self.0.try_wait().unwrap().is_none(), "server exited");
                if endpoint.check_health().await.is_ok() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("server became live");
    }

    async fn stop(&mut self) {
        assert!(
            process::Command::new("kill")
                .args(["-TERM", &self.0.id().to_string()])
                .status()
                .unwrap()
                .success()
        );
        tokio::time::timeout(Duration::from_secs(6), async {
            loop {
                if let Some(status) = self.0.try_wait().unwrap() {
                    assert!(status.success(), "server shutdown failed");
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("server shut down");
    }
}

impl Drop for ServerTestChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[tokio::test]
async fn rejects_encoding_and_declared_length_before_reading() {
    let budget = FrameBudget::default();
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
    assert_eq!(
        budget
            .receive(&headers, unreadable_body(), FrameKind::Ordinary)
            .await
            .err(),
        Some(FrameError::Encoding)
    );
    headers.insert(
        header::CONTENT_ENCODING,
        HeaderValue::from_static("identity"),
    );
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from_static("1048577"));
    assert_eq!(
        budget
            .receive(&headers, unreadable_body(), FrameKind::Ordinary)
            .await
            .err(),
        Some(FrameError::TooLarge)
    );
    headers.insert(
        header::TRANSFER_ENCODING,
        HeaderValue::from_static("chunked"),
    );
    assert_eq!(
        budget
            .receive(&headers, unreadable_body(), FrameKind::Ordinary)
            .await
            .err(),
        Some(FrameError::Length)
    );
}

#[tokio::test]
async fn checks_total_frame_bytes_and_json_depth() {
    let budget = FrameBudget::default();
    let headers = HeaderMap::new();
    for (kind, limit) in [
        (FrameKind::Ordinary, ORDINARY_FRAME_BYTES),
        (FrameKind::Document, DOCUMENT_FRAME_BYTES),
    ] {
        let exact = budget
            .receive(&headers, string_frame(limit), kind)
            .await
            .unwrap();
        assert_eq!(exact.as_bytes().len(), limit);
        drop(exact);
        assert_eq!(
            budget
                .receive(&headers, string_frame(limit + 1), kind)
                .await
                .err(),
            Some(FrameError::TooLarge)
        );
    }

    let nested = |depth| Body::from("[".repeat(depth) + "0" + &"]".repeat(depth));
    assert!(
        budget
            .receive(&headers, nested(JSON_DEPTH), FrameKind::Ordinary)
            .await
            .is_ok()
    );
    assert_eq!(
        budget
            .receive(&headers, nested(JSON_DEPTH + 1), FrameKind::Ordinary)
            .await
            .err(),
        Some(FrameError::TooLarge)
    );
    let dense = Body::from("[".to_owned() + &"0,".repeat(200_000) + "0]");
    assert_eq!(
        budget
            .receive(&headers, dense, FrameKind::Ordinary)
            .await
            .err(),
        Some(FrameError::TooLarge)
    );
    for malformed in ["[}", "{}false", "\"unterminated"] {
        assert_eq!(
            budget
                .receive(&headers, Body::from(malformed), FrameKind::Ordinary)
                .await
                .err(),
            Some(FrameError::Json)
        );
    }
}

#[tokio::test]
async fn frame_validation_and_typed_decode_agree_on_escaped_unicode() {
    let budget = FrameBudget::default();
    for (json, valid) in [
        (r#"["\u00E9","\uD83D\uDE00"]"#, true),
        (r#"["\uD800"]"#, false),
        (r#"["\uDC00"]"#, false),
        (r#"["\uD800\u0000"]"#, false),
    ] {
        let typed = axum::Json::<Vec<String>>::from_bytes(json.as_bytes());
        let admitted = budget
            .receive(&HeaderMap::new(), Body::from(json), FrameKind::Ordinary)
            .await;
        assert_eq!(typed.is_ok(), valid, "{json}");
        assert_eq!(admitted.is_ok(), valid, "{json}");
    }

    for json in [r#"{"\uD800": null}"#, r#"{"key":[{"inner":"\uDC00"}]}"#] {
        assert!(matches!(
            budget
                .receive(&HeaderMap::new(), Body::from(json), FrameKind::Ordinary)
                .await,
            Err(FrameError::Json)
        ));
    }
}

#[tokio::test]
async fn shared_decoded_bytes_exhaust_before_document_slots() {
    let budget = FrameBudget::default();
    let document = HeaderMap::from_iter([(
        header::CONTENT_LENGTH,
        HeaderValue::from(DOCUMENT_FRAME_BYTES),
    )]);
    let frame = Arc::new(
        budget
            .receive(
                &document,
                string_frame(DOCUMENT_FRAME_BYTES),
                FrameKind::Document,
            )
            .await
            .unwrap(),
    );
    let retained = frame.clone().decode::<String>().unwrap();
    assert_eq!(retained.len(), DOCUMENT_FRAME_BYTES - 2);
    assert!(matches!(
        frame.clone().decode::<String>(),
        Err(FrameError::Busy)
    ));
    drop(frame);
    assert!(matches!(
        budget
            .receive(
                &document,
                string_frame(DOCUMENT_FRAME_BYTES),
                FrameKind::Document
            )
            .await,
        Err(FrameError::Busy)
    ));
    let small = HeaderMap::from_iter([(header::CONTENT_LENGTH, HeaderValue::from_static("4"))]);
    let tiny = budget
        .receive(&small, Body::from("null"), FrameKind::Document)
        .await
        .unwrap();
    let other = budget
        .receive(&small, Body::from("null"), FrameKind::Document)
        .await
        .unwrap();
    assert_eq!(tiny.as_bytes(), other.as_bytes());
    drop(retained);
    assert!(
        budget
            .receive(
                &document,
                string_frame(DOCUMENT_FRAME_BYTES),
                FrameKind::Document
            )
            .await
            .is_ok()
    );
}

#[test]
fn stored_parts_enforce_count_order_length_digest_and_decode_budget() {
    let budget = FrameBudget::default();
    let sha = parse_hash("74234e98afe7498fb5daf1f36ac2d78acc339464f950703b8c019892f982b90b");
    let begin = |count| StoredParts::begin(budget.clone(), 4, count, sha).unwrap();
    let assembled = begin(2)
        .push(0, b"nu")
        .unwrap()
        .push(1, b"ll")
        .unwrap()
        .finish()
        .unwrap();
    assert_eq!(assembled.as_bytes(), b"null");
    assert!(assembled.into_json().is_ok());
    assert!(matches!(begin(2).push(1, b"nu"), Err(FrameError::Length)));
    assert!(matches!(
        begin(2).push(0, b"nu").unwrap().push(0, b"ll"),
        Err(FrameError::Length)
    ));
    assert!(matches!(
        begin(1).push(0, b"nullp"),
        Err(FrameError::Length)
    ));
    assert!(matches!(
        begin(2).push(0, b"nu").unwrap().finish(),
        Err(FrameError::Length)
    ));
    assert!(matches!(
        begin(1).push(0, b"taco").unwrap().finish(),
        Err(FrameError::Length)
    ));
    assert!(matches!(
        StoredParts::begin(budget.clone(), STORED_ENVELOPE_BYTES + 1, 64, sha),
        Err(FrameError::TooLarge)
    ));
    assert!(matches!(
        StoredParts::begin(budget.clone(), STORED_ENVELOPE_BYTES, 65, sha),
        Err(FrameError::TooLarge)
    ));

    static BLOCK: [u8; PART_BYTES] = [b'x'; PART_BYTES];
    static OVERLONG: [u8; PART_BYTES + 1] = [b'x'; PART_BYTES + 1];
    let hash = parse_hash("a06c26cbac8b80704f420222dae5658b88ff2da96702d12ef7a4223e9361f7c1");
    let full = || {
        StoredParts::begin(
            budget.clone(),
            STORED_ENVELOPE_BYTES,
            STORED_ENVELOPE_PARTS,
            hash,
        )
        .unwrap()
    };
    assert!(matches!(
        full().push(0, &OVERLONG),
        Err(FrameError::TooLarge)
    ));
    let mut assembler = full();
    for ordinal in 0..STORED_ENVELOPE_PARTS {
        assembler = assembler.push(ordinal, &BLOCK).unwrap();
    }
    let assembled = assembler.finish().unwrap();
    assert_eq!(assembled.as_bytes().len(), STORED_ENVELOPE_BYTES);
    assert!(matches!(assembled.into_json(), Err(FrameError::TooLarge)));
}

fn parse_hash(hex: &str) -> [u8; 32] {
    std::array::from_fn(|index| u8::from_str_radix(&hex[index * 2..index * 2 + 2], 16).unwrap())
}

#[tokio::test]
async fn production_router_bounds_projection_and_retains_queued_bytes() {
    let client_socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let operator_socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let unavailable = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let client_addr = client_socket.local_addr().unwrap();
    let operator_addr = operator_socket.local_addr().unwrap();
    drop((client_socket, operator_socket));
    let dep = unavailable.local_addr().unwrap();
    let mut server = ServerTestChild::start(client_addr, operator_addr, dep, dep);
    let url = format!("http://{client_addr}");
    server.wait_live(&url).await;
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(2))
        .build()
        .unwrap();
    for (path, status) in [
        ("project", StatusCode::OK),
        ("overflow", StatusCode::PAYLOAD_TOO_LARGE),
        ("unbudgeted", StatusCode::PAYLOAD_TOO_LARGE),
    ] {
        let response = client
            .post(format!("{url}/fixture/{path}"))
            .body("null")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), status);
        assert_eq!(
            response.bytes().await.unwrap().len(),
            if status.is_success() {
                ORDINARY_OUTPUT_BYTES
            } else {
                0
            }
        );
    }
    server.stop().await;

    let budget = FrameBudget::default();
    let document = HeaderMap::from_iter([(
        header::CONTENT_LENGTH,
        HeaderValue::from(DOCUMENT_FRAME_BYTES),
    )]);
    let _frame = budget
        .receive(
            &document,
            string_frame(DOCUMENT_FRAME_BYTES),
            FrameKind::Document,
        )
        .await
        .unwrap();
    let held: Vec<_> = (0..31)
        .map(|_| {
            budget
                .project(|output| output.write_all(b"null"))
                .unwrap()
                .into_response()
        })
        .collect();
    assert!(matches!(budget.project(|_| Ok(())), Err(FrameError::Busy)));
    drop(held);
    assert!(budget.project(|_| Ok(())).is_ok());
}

#[tokio::test]
async fn bounds_memory_while_peers_stall_and_releases_on_disconnect() {
    let budget = FrameBudget::default();
    let mut waits = Vec::new();
    for _ in 0..4 {
        let (drained, wait) = tokio::sync::oneshot::channel();
        let stream = string_chunks(DOCUMENT_FRAME_BYTES).chain(stream::once(async move {
            let _ = drained.send(());
            std::future::pending().await
        }));
        let budget = budget.clone();
        let task = tokio::spawn(async move {
            budget
                .receive(
                    &HeaderMap::new(),
                    Body::from_stream(stream),
                    FrameKind::Document,
                )
                .await
        });
        waits.push((task, wait));
    }
    for (_, wait) in &mut waits {
        tokio::time::timeout(std::time::Duration::from_secs(4), wait)
            .await
            .expect("fixture finished sending")
            .expect("fixture reached stall");
    }
    assert_eq!(
        budget
            .receive(&HeaderMap::new(), unreadable_body(), FrameKind::Document)
            .await
            .err()
            .map(FrameError::status),
        Some(StatusCode::TOO_MANY_REQUESTS)
    );
    // Leave a window for the external 200 ms process RSS sampler.
    tokio::time::sleep(std::time::Duration::from_millis(450)).await;
    for (task, _) in waits {
        task.abort();
        let _ = task.await;
    }
    assert!(
        budget
            .receive(
                &HeaderMap::new(),
                string_frame(DOCUMENT_FRAME_BYTES),
                FrameKind::Document
            )
            .await
            .is_ok()
    );
}

fn unreadable_body() -> Body {
    Body::from_stream(stream::poll_fn(
        |_| -> std::task::Poll<Option<Result<Bytes, Infallible>>> {
            panic!("a refused body was read")
        },
    ))
}

fn string_chunks(size: usize) -> impl futures_util::Stream<Item = Result<Bytes, Infallible>> {
    let payload = size - 2;
    let chunks = (0..payload.div_ceil(CHUNK)).map(move |ordinal| {
        Ok(Bytes::from_static(
            &BLOCK[..CHUNK.min(payload - ordinal * CHUNK)],
        ))
    });
    stream::iter([Ok(Bytes::from_static(b"\""))])
        .chain(stream::iter(chunks))
        .chain(stream::iter([Ok(Bytes::from_static(b"\""))]))
}

fn string_frame(size: usize) -> Body {
    Body::from_stream(string_chunks(size))
}
