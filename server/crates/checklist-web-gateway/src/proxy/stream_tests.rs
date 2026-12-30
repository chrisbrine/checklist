use super::*;
use futures_util::StreamExt;
use tokio::time::{Duration, Instant};

#[test]
fn session_and_global_admission_are_fail_fast_and_release_both_leases() {
    let sessions = Sessions::default();
    let global = Arc::new(Semaphore::new(STREAM_LIMIT));
    let metrics = Arc::new(GatewayMetrics::new());
    let session = || sessions.establish(None, "reader", false).unwrap().1;
    let first = session();
    let reserve = |s| Gateway::reserve(&global, &metrics, s);
    let mut held = vec![reserve(&first).unwrap(), reserve(&first).unwrap()];
    assert_eq!(reserve(&first).err(), Some(StatusCode::TOO_MANY_REQUESTS));
    assert_eq!(global.available_permits(), 14);
    let others: Vec<_> = (0..15).map(|_| session()).collect();
    for next in &others[..14] {
        held.push(reserve(next).unwrap());
    }
    assert_eq!(
        reserve(&others[14]).err(),
        Some(StatusCode::TOO_MANY_REQUESTS)
    );
    drop(held);
    assert_eq!(global.available_permits(), 16);
    assert_eq!(first.streams.available_permits(), 2);
}

fn open_stream_with(
    reply: reqwest::Response,
    rollover: Duration,
    auth_expires: Duration,
) -> (Arc<Semaphore>, Arc<Session>, Body) {
    let (_, session) = Sessions::default()
        .establish(None, "reader", false)
        .unwrap();
    let global = Arc::new(Semaphore::new(STREAM_LIMIT));
    let metrics = Arc::new(GatewayMetrics::new());
    let lease = Gateway::reserve(&global, &metrics, &session).unwrap();
    let now = Instant::now();
    let body = stream::body(
        reply,
        lease,
        CancellationToken::new(),
        session.revoked.clone(),
        stream::StreamDeadlines {
            rollover: now + rollover,
            auth_expires: now + auth_expires,
        },
        Receipt::new(),
    );
    (global, session, body)
}

fn open_stream(reply: reqwest::Response) -> (Arc<Semaphore>, Arc<Session>, Body) {
    open_stream_with(reply, stream::LIFE, stream::LIFE)
}

#[tokio::test]
async fn stalled_tab_is_cut_off_on_revoke_without_draining_queued_changes() {
    let payload = "event: ready\nid: cursor\ndata: {}\n\n".repeat(500);
    let (global, session, body) = open_stream(axum::http::Response::new(payload).into());
    let mut frames = body.into_data_stream();
    assert_eq!(
        frames.next().await.unwrap().unwrap(),
        "event: ready\nid: cursor\ndata: {}\n\n"
    );
    tokio::task::yield_now().await;
    assert_eq!(global.available_permits(), 15);
    session.revoked.cancel();
    let _restored = timeout(Duration::from_secs(1), global.acquire_many(16))
        .await
        .unwrap()
        .unwrap();
    assert!(frames.next().await.unwrap().is_err());
    assert!(frames.next().await.is_none());
    assert_eq!(session.streams.available_permits(), 2);
}

#[tokio::test]
async fn clean_upstream_eof_drains_final_change_and_reset_frames_without_abort() {
    let change =
        "event: change\nid: c1\ndata: {\"project_id\":\"p\",\"projection\":\"tickets\"}\n\n";
    let reset = "event: reset\ndata: {\"reason\":\"CURSOR_RESET\"}\n\n";
    let (global, session, body) =
        open_stream(axum::http::Response::new(format!("{change}{reset}")).into());
    let mut frames = body.into_data_stream();
    // Give the producer time to finish pumping and observe upstream EOF first.
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(frames.next().await.unwrap().unwrap(), change);
    assert_eq!(frames.next().await.unwrap().unwrap(), reset);
    assert!(frames.next().await.is_none());
    let _restored = timeout(Duration::from_secs(1), global.acquire_many(16))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(session.streams.available_permits(), 2);
}

#[tokio::test]
async fn normal_rollover_ends_cleanly_while_auth_expiry_aborts() {
    let clean = open_idle_stream(Duration::from_millis(25), stream::LIFE).await;
    assert!(clean.into_data_stream().next().await.is_none());

    let expired = open_idle_stream(stream::LIFE, Duration::from_millis(25)).await;
    let mut stream = expired.into_data_stream();
    assert!(stream.next().await.unwrap().is_err());
    assert!(stream.next().await.is_none());
}

#[tokio::test]
async fn truncated_mid_frame_eof_aborts_stream() {
    let (_global, _session, body) =
        open_stream(axum::http::Response::new("event: change\nid: c1\ndata: {}").into());
    let mut frames = body.into_data_stream();
    assert!(frames.next().await.unwrap().is_err());
    assert!(frames.next().await.is_none());
}

async fn open_idle_stream(rollover: Duration, auth_expires: Duration) -> Body {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let _ = socket.read(&mut [0; 1024]).await;
        let _ = socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n")
            .await;
        tokio::time::sleep(Duration::from_secs(5)).await;
    });
    let _ = rustls::crypto::ring::default_provider().install_default();
    let reply = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(format!("http://{address}/events"))
        .send()
        .await
        .unwrap();
    open_stream_with(reply, rollover, auth_expires).2
}
