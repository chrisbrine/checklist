use super::*;
use crate::base::{
    bounded_server,
    framing::FrameBudget,
    routing::{authority_ingress, client_allowlist, client_egress, stream_ingress},
};
use axum::{
    Router,
    body::{Body, Bytes},
    extract::ConnectInfo,
    response::{IntoResponse, Response},
    routing::{MethodFilter, get, on, post},
};
use axum_server::{
    Control,
    tls_rustls::{RustlsAcceptor, RustlsConfig},
};
use reqwest::{Method, StatusCode, header};
use rustls::pki_types::{CertificateDer, pem::PemObject};
use std::{
    convert::Infallible,
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::{Notify, mpsc},
    time::timeout,
};

#[derive(Default)]
pub(super) struct WriteProbe {
    pub(super) blocked: Notify,
    pub(super) bytes: AtomicUsize,
}

#[tokio::test]
async fn stalled_peer_times_out_while_socket_write_is_pending() {
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = socket.local_addr().unwrap();
    let listener = LimitedListener::new(socket, 1);
    let _unread_peer = TcpStream::connect(address).await.unwrap();
    let (mut stream, _) = listener.accept_stream().await.unwrap();
    let result = timeout(
        SEND_BUDGET + Duration::from_secs(3),
        fill_socket(&mut stream),
    )
    .await
    .expect("the listener must wake while the peer is stalled");
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
}

async fn fill_socket(stream: &mut LimitedStream) -> io::Result<()> {
    let block = [0; 32 * 1024];
    for _ in 0..2048 {
        stream.write_all(&block).await?;
    }
    Ok(())
}

async fn serve_https(
    router: Router,
    method: Method,
    path: &str,
) -> (
    Control,
    tokio::task::JoinHandle<io::Result<()>>,
    reqwest::RequestBuilder,
) {
    let (tls, trust) = synthetic_tls().await;
    let client = reqwest::Client::builder()
        .no_proxy()
        .http1_only()
        .tls_certs_only([trust])
        .timeout(Duration::from_secs(45))
        .build()
        .unwrap();
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = socket.local_addr().unwrap().port();
    let control = Control::new();
    let routes = if path == "/v1/events" {
        stream_ingress(router, FrameBudget::default())
    } else {
        router
    };
    let routes = client_egress(routes);
    let server = tokio::spawn(
        bounded_server(socket, 1, &control)
            .acceptor(RustlsAcceptor::new(tls))
            .serve(routes.into_make_service_with_connect_info::<TransportOutput>()),
    );
    (
        control,
        server,
        client.request(method, format!("https://localhost:{port}{path}")),
    )
}

#[tokio::test]
async fn https_receipt_wait_survives_socket_idle_deadline() {
    let path = "/v1/operations/test/wait";
    let router = Router::new().route(
        path,
        get(
            |ConnectInfo(output): ConnectInfo<TransportOutput>| async move {
                let deadline = Instant::now() + CONNECTION_IDLE + Duration::from_secs(1);
                let _wait = output.receipt_wait.begin();
                tokio::time::sleep_until(deadline).await;
                let mut response = StatusCode::ACCEPTED.into_response();
                response
                    .extensions_mut()
                    .insert(StreamAuthority::new(|| async { true }));
                response
            },
        ),
    );
    let (control, server, request) = serve_https(router, Method::GET, path).await;
    let reply = request.send().await;
    control.graceful_shutdown(Some(Duration::from_secs(1)));
    server.await.unwrap().unwrap();
    assert_eq!(reply.unwrap().status(), StatusCode::ACCEPTED);
}

#[tokio::test]
async fn pipelined_read_preserves_receipt_wait_deadline() {
    let wait = CONNECTION_IDLE * 2 + Duration::from_secs(4);
    let router = Router::new()
        .route(
            "/wait",
            get(
                move |ConnectInfo(output): ConnectInfo<TransportOutput>| async move {
                    let deadline = Instant::now() + wait;
                    let _wait = output.receipt_wait.begin();
                    tokio::time::sleep_until(deadline).await;
                    "wait completed"
                },
            ),
        )
        .route("/next", get(|| async { "pipeline completed" }));
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = socket.local_addr().unwrap();
    let control = Control::new();
    let server = tokio::spawn(
        bounded_server(socket, 1, &control)
            .serve(router.into_make_service_with_connect_info::<TransportOutput>()),
    );
    let mut peer = TcpStream::connect(address).await.unwrap();
    let started = Instant::now();
    peer.write_all(b"GET /wait HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .await
        .unwrap();
    tokio::time::sleep(CONNECTION_IDLE + Duration::from_secs(1)).await;
    peer.write_all(b"GET /next HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let mut reply = String::new();
    let read = tokio::time::timeout_at(
        started + wait + Duration::from_secs(3),
        peer.read_to_string(&mut reply),
    )
    .await;
    control.shutdown();
    server.await.unwrap().unwrap();

    read.unwrap().unwrap();
    assert!(
        started.elapsed() >= wait,
        "connection closed before the wait deadline"
    );
    assert!(reply.contains("wait completed"), "{reply}");
    assert!(reply.ends_with("pipeline completed"), "{reply}");
}

fn revocable_authority(allowed: Arc<AtomicBool>, refused: Arc<Notify>) -> StreamAuthority {
    StreamAuthority::new(move || {
        let (allowed, refused) = (allowed.clone(), refused.clone());
        async move {
            let allowed = allowed.load(Ordering::Acquire);
            if !allowed {
                refused.notify_one();
            }
            allowed
        }
    })
}

async fn stream_response(
    output: TransportOutput,
    probes: mpsc::Sender<Arc<WriteProbe>>,
    authority: StreamAuthority,
) -> Response {
    probes
        .try_send(output.probe)
        .unwrap_or_else(|_| panic!("single connection"));
    let block = Bytes::from_static(&[b'x'; 32 * 1024]);
    let stream = futures_util::stream::repeat(Ok::<_, Infallible>(block));
    let mut response = Response::new(Body::from_stream(stream));
    response.extensions_mut().insert(authority);
    response
}

#[tokio::test]
async fn pending_https_write_drops_buffered_bytes_when_authority_is_revoked() {
    let allowed = Arc::new(AtomicBool::new(true));
    let refused = Arc::new(Notify::new());
    let authority = revocable_authority(allowed.clone(), refused.clone());
    let (probes, mut probe) = mpsc::channel(1);
    let router = Router::new().route(
        "/v1/events",
        get(move |ConnectInfo(output): ConnectInfo<TransportOutput>| {
            stream_response(output, probes, authority)
        }),
    );
    let (control, server, request) = serve_https(router, Method::GET, "/v1/events").await;
    let mut reply = request.send().await.unwrap();
    assert!(reply.status().is_success());
    let probe = probe.recv().await.unwrap();
    timeout(Duration::from_secs(3), probe.blocked.notified())
        .await
        .expect("TLS must have bytes waiting on a full TCP socket");
    let sent = probe.bytes.load(Ordering::Relaxed);
    allowed.store(false, Ordering::Release);
    let drain = async { while let Ok(Some(_)) = reply.chunk().await {} };
    timeout(Duration::from_secs(3), async {
        tokio::join!(drain, refused.notified());
    })
    .await
    .expect("the next HTTPS write must check authority and abort");
    assert_eq!(probe.bytes.load(Ordering::Relaxed), sent);
    control.shutdown();
    server.await.unwrap().unwrap();
}

async fn heartbeat_response() -> Response {
    let body = futures_util::stream::unfold(0, |sent| async move {
        if sent > 0 {
            // Keep the quiet interval beyond the ordinary HTTP idle
            // deadline to model time spent checking a heartbeat.
            tokio::time::sleep(checklist_api::activity::HEARTBEAT + Duration::from_millis(75))
                .await;
        }
        Some((
            Ok::<_, Infallible>(Bytes::from_static(b": heartbeat\n\n")),
            sent + 1,
        ))
    });
    let mut response = Response::new(Body::from_stream(body));
    response
        .extensions_mut()
        .insert(StreamAuthority::new(|| async { true }));
    response
}

#[tokio::test]
async fn quiet_https_connection_allows_successive_heartbeat_checks() {
    let router = Router::new().route("/v1/events", get(heartbeat_response));
    let (control, server, request) = serve_https(router, Method::GET, "/v1/events").await;
    let mut response = request.send().await.unwrap();
    for _ in 0..3 {
        let bytes = timeout(Duration::from_secs(18), response.chunk())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(bytes, b": heartbeat\n\n"[..]);
    }
    drop(response);
    control.shutdown();
    server.await.unwrap().unwrap();
}

#[derive(Default)]
struct PausedProof {
    paused: AtomicBool,
    reached: Notify,
    retired: Notify,
}

impl PausedProof {
    fn authority(self: &Arc<Self>) -> StreamAuthority {
        let proof = self.clone();
        StreamAuthority::new(move || proof.clone().check())
    }

    async fn check(self: Arc<Self>) -> bool {
        if !self.paused.load(Ordering::Acquire) {
            return true;
        }
        self.reached.notify_one();
        self.retired.notified().await;
        false
    }
}

#[tokio::test]
async fn finite_https_outputs_require_current_authority_at_the_socket() {
    for (method, path, format, status) in [
        (Method::POST, "/mcp", "application/json", StatusCode::OK),
        (Method::POST, "/mcp", "text/event-stream", StatusCode::OK),
        (
            Method::POST,
            "/mcp",
            "application/json",
            StatusCode::ACCEPTED,
        ),
        (
            Method::POST,
            "/mcp",
            "text/event-stream",
            StatusCode::ACCEPTED,
        ),
        (
            Method::GET,
            "/v1/operations/test/wait",
            "application/json",
            StatusCode::ACCEPTED,
        ),
        (
            Method::GET,
            "/v1/operations/test",
            "application/json",
            StatusCode::OK,
        ),
        (
            Method::GET,
            "/v1/commands/test",
            "application/json",
            StatusCode::CONFLICT,
        ),
    ] {
        assert_fenced_response(method, path, format, status).await;
    }
}

async fn assert_fenced_response(
    method: Method,
    path: &str,
    format: &'static str,
    status: StatusCode,
) {
    let proof = Arc::new(PausedProof::default());
    let authority = proof.authority();
    let marker = "fixture receipt body";
    let handler = move || async move {
        let mut response = (status, [(header::CONTENT_TYPE, format)], marker).into_response();
        response.extensions_mut().insert(authority);
        response
    };
    let filter = MethodFilter::try_from(method.clone()).unwrap();
    let router = Router::new().route(path, on(filter, handler));
    let (control, server, request) = serve_https(router, method, path).await;
    let allowed = request.try_clone().unwrap().send().await.unwrap();
    assert_eq!(allowed.status(), status);
    assert_eq!(allowed.headers()[header::CONNECTION], "close");
    assert_eq!(allowed.text().await.unwrap(), marker);

    proof.paused.store(true, Ordering::Release);
    let pending = tokio::spawn(request.send());
    timeout(Duration::from_secs(3), proof.reached.notified())
        .await
        .expect("the TLS socket did not reach the response proof");
    proof.retired.notify_one();
    let refused = timeout(Duration::from_secs(3), pending)
        .await
        .unwrap()
        .unwrap();
    assert!(
        refused.is_err(),
        "{path} delivered a response after refusal"
    );
    control.shutdown();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn protected_success_without_a_proof_discards_its_body() {
    let path = "/v1/commands/test";
    let router = Router::new().route(path, get(|| async { "missing proof" }));
    let (control, server, request) = serve_https(router, Method::GET, path).await;
    let response = request.send().await.unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(response.headers()[header::CONNECTION], "close");
    assert!(response.bytes().await.unwrap().is_empty());
    control.shutdown();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn client_tls_ingress_checks_host_target_encoding_and_proxy_headers() {
    let hostname = "api.fixture.test";
    let router = Router::new().route("/mcp", post(client_ingress_probe));
    let router = authority_ingress(client_allowlist(router), hostname.parse().unwrap());
    let (control, server, request) = serve_https(router, Method::POST, "/mcp").await;
    assert_ingress_status(
        request
            .try_clone()
            .unwrap()
            .header(header::HOST, "wrong.fixture.test"),
        StatusCode::MISDIRECTED_REQUEST,
    )
    .await;
    let request = request.header(header::HOST, hostname);
    let (client, long_target) = request.try_clone().unwrap().build_split();
    let mut long_target = long_target.unwrap();
    long_target.url_mut().set_query(Some(
        &"x".repeat(checklist_api::base::limits::MAX_REQUEST_TARGET),
    ));
    assert_eq!(
        client.execute(long_target).await.unwrap().status(),
        StatusCode::URI_TOO_LONG,
    );
    assert_ingress_status(
        request
            .try_clone()
            .unwrap()
            .header(header::CONTENT_ENCODING, "gzip"),
        StatusCode::UNSUPPORTED_MEDIA_TYPE,
    )
    .await;
    assert_ingress_status(
        request
            .header("x-forwarded-user", "forged")
            .header("remote-user", "forged")
            .header("x-authelia-groups", "forged")
            .header(header::ORIGIN, "https://api.fixture.test")
            .header("mcp-protocol-version", "2026-07-28"),
        StatusCode::NO_CONTENT,
    )
    .await;
    control.shutdown();
    server.await.unwrap().unwrap();
}

async fn assert_ingress_status(request: reqwest::RequestBuilder, status: StatusCode) {
    assert_eq!(request.send().await.unwrap().status(), status);
}

async fn client_ingress_probe(headers: axum::http::HeaderMap) -> Response {
    for field in ["x-forwarded-user", "remote-user", "x-authelia-groups"] {
        assert!(!headers.contains_key(field));
    }
    assert_eq!(headers[header::ORIGIN], "https://api.fixture.test");
    assert_eq!(headers["mcp-protocol-version"], "2026-07-28");
    let mut response = StatusCode::NO_CONTENT.into_response();
    response
        .extensions_mut()
        .insert(StreamAuthority::new(|| async { true }));
    response
}

async fn synthetic_tls() -> (RustlsConfig, reqwest::Certificate) {
    // Use a synthetic one-run key. Both the key and certificate stay in memory.
    let pem = Command::new("openssl")
        .args([
            "req",
            "-x509",
            "-newkey",
            "ec",
            "-pkeyopt",
            "ec_paramgen_curve:P-256",
            "-nodes",
            "-subj",
            "/CN=localhost",
            "-addext",
            "subjectAltName=DNS:localhost",
            "-addext",
            "basicConstraints=critical,CA:FALSE",
            "-addext",
            "extendedKeyUsage=serverAuth",
            "-days",
            "1",
            "-keyout",
            "/dev/stdout",
        ])
        .stderr(Stdio::null())
        .output()
        .unwrap();
    assert!(pem.status.success());
    let cert = CertificateDer::from_pem_slice(&pem.stdout).unwrap();
    let trust = reqwest::Certificate::from_der(cert.as_ref()).unwrap();
    let tls = RustlsConfig::from_pem(pem.stdout.clone(), pem.stdout)
        .await
        .unwrap();
    (tls, trust)
}
