use super::*;

#[tokio::test]
async fn idle_keepalive_connection_survives_pause_beyond_first_request_timeout() {
    let checks = Arc::new(AtomicUsize::new(0));
    let peers = Arc::new(Mutex::new(HashSet::new()));
    let body = Bytes::from_static(b"{\"ok\":true}");
    let (h_checks, h_peers) = (checks.clone(), peers.clone());
    let router = Router::new().route(
        "/mcp",
        post(move |ConnectInfo(output): ConnectInfo<TransportOutput>| {
            burst_reply(output, h_checks.clone(), h_peers.clone(), body.clone())
        }),
    );
    let (control, server, request) = serve_https(router, Method::POST, "/mcp").await;
    let first = request.try_clone().unwrap().send().await.unwrap();
    assert_eq!(first.status(), StatusCode::OK);
    assert_eq!(first.text().await.unwrap(), "{\"ok\":true}");

    // Exceed FIRST_REQUEST_TIMEOUT (3 s) while staying well inside CONNECTION_IDLE (15 s).
    tokio::time::sleep(Duration::from_millis(3300)).await;

    let second = request.send().await.unwrap();
    assert_eq!(second.status(), StatusCode::OK);
    assert_eq!(second.text().await.unwrap(), "{\"ok\":true}");
    assert_eq!(
        peers.lock().unwrap().len(),
        1,
        "keep-alive socket must survive >3 s idle pause without reconnect"
    );
    assert_eq!(checks.load(Ordering::Relaxed), 2);
    control.shutdown();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn slowloris_incomplete_first_request_times_out_at_first_request_limit() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let router = Router::new().route("/mcp", post(|| async { StatusCode::OK }));
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = socket.local_addr().unwrap();
    let control = axum_server::Control::new();
    let server = tokio::spawn(
        crate::base::bounded_server(socket, 1, &control)
            .serve(router.into_make_service_with_connect_info::<TransportOutput>()),
    );
    let mut peer = TcpStream::connect(address).await.unwrap();
    let started = Instant::now();
    peer.write_all(b"POST /mcp HTTP/1.1\r\nHost: localhost\r\n")
        .await
        .unwrap();
    let mut buf = [0u8; 64];
    let read = timeout(Duration::from_secs(6), peer.read(&mut buf))
        .await
        .expect("incomplete first request must close near FIRST_REQUEST_TIMEOUT");
    let elapsed = started.elapsed();
    assert!(
        matches!(read, Ok(0) | Err(_)),
        "expected connection close, got {read:?}"
    );
    assert!(
        elapsed >= Duration::from_millis(2500) && elapsed < Duration::from_secs(6),
        "unexpected slowloris timeout elapsed={elapsed:?}"
    );
    control.shutdown();
    server.await.unwrap().unwrap();
}
