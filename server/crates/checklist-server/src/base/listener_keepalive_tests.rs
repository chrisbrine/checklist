use super::tests::{WriteProbe, revocable_authority, serve_https, stream_response};
use super::*;
use axum::{
    Router,
    body::{Body, Bytes},
    extract::ConnectInfo,
    response::{IntoResponse, Response},
    routing::{MethodFilter, get, on, post},
};
use reqwest::{Method, StatusCode, header};
use std::{
    collections::HashSet,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};
use tokio::{
    sync::{Notify, mpsc},
    time::timeout,
};

fn counted_authority(checks: Arc<AtomicUsize>) -> StreamAuthority {
    StreamAuthority::new(move || {
        let checks = checks.clone();
        async move {
            checks.fetch_add(1, Ordering::Relaxed);
            true
        }
    })
}

async fn burst_reply(
    output: TransportOutput,
    checks: Arc<AtomicUsize>,
    peers: Arc<Mutex<HashSet<SocketAddr>>>,
    body: Bytes,
) -> Response {
    peers.lock().unwrap().insert(output.addresses.unwrap().1);
    let mut response = (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json")],
        body,
    )
        .into_response();
    response.extensions_mut().insert(counted_authority(checks));
    response
}

async fn fenced_payload(authority: StreamAuthority) -> Response {
    let mut response = (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json")],
        "sensitive payload",
    )
        .into_response();
    response.extensions_mut().insert(authority);
    response
}

async fn event_ok_reply() -> Response {
    let mut response = Response::new(Body::from(": ok\n\n"));
    response
        .extensions_mut()
        .insert(StreamAuthority::new(|| async { true }));
    response
}

async fn static_status_reply(status: StatusCode) -> StatusCode {
    status
}

#[tokio::test]
async fn accepted_socket_enables_tcp_nodelay() {
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = socket.local_addr().unwrap();
    let listener = LimitedListener::new(socket, 2);
    let _peer = TcpStream::connect(address).await.unwrap();
    let (stream, _) = listener.accept_stream().await.unwrap();
    assert!(stream.stream.nodelay().unwrap());
}

#[tokio::test]
async fn finite_mcp_responses_reuse_https_connection_and_collapse_burst_egress_checks() {
    let checks = Arc::new(AtomicUsize::new(0));
    let peers = Arc::new(Mutex::new(HashSet::new()));
    let body = Bytes::from(vec![b'a'; 128 * 1024]);
    let handler_checks = checks.clone();
    let handler_peers = peers.clone();
    let router = Router::new().route(
        "/mcp",
        post(move |ConnectInfo(output): ConnectInfo<TransportOutput>| {
            burst_reply(
                output,
                handler_checks.clone(),
                handler_peers.clone(),
                body.clone(),
            )
        }),
    );
    let (control, server, request) = serve_https(router, Method::POST, "/mcp").await;
    for _ in 0..3 {
        let reply = request.try_clone().unwrap().send().await.unwrap();
        assert_eq!(reply.status(), StatusCode::OK);
        assert!(!reply.headers().contains_key(header::CONNECTION));
        assert_eq!(reply.bytes().await.unwrap().len(), 128 * 1024);
    }
    assert_eq!(peers.lock().unwrap().len(), 1);
    assert_eq!(checks.load(Ordering::Relaxed), 3);
    control.shutdown();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn keepalive_connection_enforces_revocation_on_subsequent_request() {
    let allowed = Arc::new(AtomicBool::new(true));
    let refused = Arc::new(Notify::new());
    let authority = revocable_authority(allowed.clone(), refused.clone());
    let router = Router::new().route("/mcp", post(move || fenced_payload(authority.clone())));
    let (control, server, request) = serve_https(router, Method::POST, "/mcp").await;
    let first = request.try_clone().unwrap().send().await.unwrap();
    assert_eq!(first.status(), StatusCode::OK);
    assert!(!first.headers().contains_key(header::CONNECTION));
    assert_eq!(first.text().await.unwrap(), "sensitive payload");

    allowed.store(false, Ordering::Release);
    let second = timeout(Duration::from_secs(3), request.send())
        .await
        .expect("revoked request on reused keep-alive connection must fail quickly");
    assert!(second.is_err(), "revoked authority must abort response");
    timeout(Duration::from_secs(3), refused.notified())
        .await
        .expect("second request on keep-alive connection must run live authority check");
    control.shutdown();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn errors_and_streams_keep_connection_close() {
    for status in [
        StatusCode::UNAUTHORIZED,
        StatusCode::FORBIDDEN,
        StatusCode::TOO_MANY_REQUESTS,
        StatusCode::SERVICE_UNAVAILABLE,
        StatusCode::INTERNAL_SERVER_ERROR,
    ] {
        let router = Router::new().route("/mcp", post(move || static_status_reply(status)));
        let (control, server, request) = serve_https(router, Method::POST, "/mcp").await;
        let reply = request.send().await.unwrap();
        assert_eq!(reply.status(), status);
        assert_eq!(reply.headers()[header::CONNECTION], "close");
        control.shutdown();
        server.await.unwrap().unwrap();
    }
    let router = Router::new().route("/v1/events", get(event_ok_reply));
    let (control, server, request) = serve_https(router, Method::GET, "/v1/events").await;
    let reply = request.send().await.unwrap();
    assert_eq!(reply.status(), StatusCode::OK);
    assert_eq!(reply.headers()[header::CONNECTION], "close");
    let _ = reply.bytes().await.unwrap();
    control.shutdown();
    server.await.unwrap().unwrap();
}

pub(super) async fn assert_backpressure_revocation(method: Method, path: &str) {
    let allowed = Arc::new(AtomicBool::new(true));
    let refused = Arc::new(Notify::new());
    let authority = revocable_authority(allowed.clone(), refused.clone());
    let (probes, mut probe) = mpsc::channel::<Arc<WriteProbe>>(1);
    let filter = MethodFilter::try_from(method.clone()).unwrap();
    let router = Router::new().route(
        path,
        on(
            filter,
            move |ConnectInfo(output): ConnectInfo<TransportOutput>| {
                stream_response(output, probes, authority)
            },
        ),
    );
    let (control, server, request) = serve_https(router, method, path).await;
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
    .expect("backpressured HTTPS write must recheck authority and abort");
    assert_eq!(probe.bytes.load(Ordering::Relaxed), sent);
    control.shutdown();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn stalled_finite_response_rechecks_authority_after_backpressure() {
    assert_backpressure_revocation(Method::POST, "/mcp").await;
}

async fn next_channel_frame(
    (mut rx, auth): (mpsc::Receiver<&'static [u8]>, StreamAuthority),
) -> Option<(Bytes, (mpsc::Receiver<&'static [u8]>, StreamAuthority))> {
    let frame = rx.recv().await?;
    auth.set_fresh_verification(true);
    Some((Bytes::from_static(frame), (rx, auth)))
}

async fn open_sse_channel(
    authority: StreamAuthority,
    body_rx: Arc<tokio::sync::Mutex<Option<mpsc::Receiver<&'static [u8]>>>>,
) -> Response {
    let rx = body_rx.lock().await.take().unwrap();
    let body =
        checklist_api::base::stream::unfold_body((rx, authority.clone()), next_channel_frame);
    let mut response = Response::new(body);
    response.extensions_mut().insert(authority);
    response
}

fn sse_channel_router(authority: StreamAuthority, rx: mpsc::Receiver<&'static [u8]>) -> Router {
    let body_rx = Arc::new(tokio::sync::Mutex::new(Some(rx)));
    Router::new().route(
        "/v1/events",
        get(move || open_sse_channel(authority.clone(), body_rx.clone())),
    )
}

#[tokio::test]
async fn streaming_response_coalesces_fresh_verification_and_notifies_write_complete() {
    let checks = Arc::new(AtomicUsize::new(0));
    let written = Arc::new(AtomicUsize::new(0));
    let (checks_clone, written_clone) = (checks.clone(), written.clone());
    let authority = counted_authority(checks_clone).with_write_complete(move || {
        written_clone.fetch_add(1, Ordering::SeqCst);
    });
    let (tx, rx) = mpsc::channel::<&'static [u8]>(4);
    let router = sse_channel_router(authority, rx);
    let (control, server, request) = serve_https(router, Method::GET, "/v1/events").await;
    let mut reply = request.send().await.unwrap();
    assert_eq!(reply.status(), StatusCode::OK);
    tx.send(b": f1\n\n").await.unwrap();
    assert_eq!(reply.chunk().await.unwrap().unwrap(), &b": f1\n\n"[..]);
    let after_first = checks.load(Ordering::SeqCst);
    for frame in [b": f2\n\n".as_slice(), b": f3\n\n".as_slice()] {
        tx.send(frame).await.unwrap();
        assert_eq!(reply.chunk().await.unwrap().unwrap(), frame);
    }
    assert_eq!(checks.load(Ordering::SeqCst), after_first);
    assert!(written.load(Ordering::SeqCst) >= 3);
    drop(tx);
    let _ = reply.chunk().await;
    control.shutdown();
    server.await.unwrap().unwrap();
}

#[path = "listener_keepalive_timeout_tests.rs"]
mod timeout_tests;
