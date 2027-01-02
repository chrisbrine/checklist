use super::{ServerTestChild, process_files, read_http_head};
use axum::http::StatusCode;
use std::{net::SocketAddr, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[tokio::test]
async fn stalled_operator_connections_release_capacity() {
    let (mut server, client_url, operator_addr, _dependency) = ServerTestChild::isolated().await;

    let mut kept = tokio::net::TcpStream::connect(operator_addr).await.unwrap();
    kept.write_all(format!("HEAD /metrics HTTP/1.1\r\nHost: {operator_addr}\r\n\r\n").as_bytes())
        .await
        .unwrap();
    let response_header = tokio::time::timeout(Duration::from_secs(2), read_http_head(&mut kept))
        .await
        .unwrap();
    assert!(response_header.starts_with(b"HTTP/1.1 405"));
    kept.write_all(b"GET /metrics HTTP/1.1\r\nHost:")
        .await
        .unwrap();
    let mut stalled = Vec::new();
    for _ in 1..8 {
        let mut peer = tokio::net::TcpStream::connect(operator_addr).await.unwrap();
        peer.write_all(b"GET /metrics HTTP/1.1\r\nHost:")
            .await
            .unwrap();
        stalled.push(peer);
    }
    check_stalled_operator_peers(stalled, kept, &client_url, operator_addr).await;
    server.stop().await;
}

async fn check_stalled_operator_peers(
    stalled: Vec<tokio::net::TcpStream>,
    kept: tokio::net::TcpStream,
    client_url: &str,
    operator_addr: SocketAddr,
) {
    let start = tokio::time::Instant::now();
    // CL-1002 permits 3 s for initial headers and 15 s for reused peers.
    // Measure each closure alongside the probes with 1 s of scheduling slack.
    let first = stalled.into_iter().map(|peer| (peer, 4));
    let closes = first
        .chain([(kept, 16)])
        .map(|(mut peer, seconds)| async move {
            let deadline = start + Duration::from_secs(seconds);
            let mut result = Vec::new();
            let read = tokio::time::timeout_at(deadline, peer.read_to_end(&mut result))
                .await
                .expect("stalled socket closed");
            // Tokio may return a ready read even when the timer has expired.
            assert!(
                tokio::time::Instant::now() <= deadline,
                "late closure at {seconds}s limit"
            );
            assert!(read.is_err() || result.is_empty() || result.starts_with(b"HTTP/1.1 408"));
        });
    tokio::join!(
        futures_util::future::join_all(closes),
        check_probes(client_url, operator_addr)
    );
}

async fn check_probes(client_url: &str, operator_addr: SocketAddr) {
    let client = process_files::http_client_builder()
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
}
