use super::*;
use futures_util::StreamExt;
use tokio::time::{Duration, Instant};

#[test]
fn session_and_global_admission_are_fail_fast_and_release_both_leases() {
    let sessions = Sessions::default();
    let global = Arc::new(Semaphore::new(STREAM_LIMIT));
    let session = || sessions.establish(None, "reader", false).unwrap().1;
    let first = session();
    let reserve = |s| Gateway::reserve(&global, s);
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

#[tokio::test]
async fn stalled_tab_is_cut_off_on_revoke_without_draining_queued_changes() {
    let (_, session) = Sessions::default()
        .establish(None, "reader", false)
        .unwrap();
    let global = Arc::new(Semaphore::new(STREAM_LIMIT));
    let lease = Gateway::reserve(&global, &session).unwrap();
    let payload = "event: ready\nid: cursor\ndata: {}\n\n".repeat(500);
    let reply = axum::http::Response::new(payload);
    let body = stream::body(
        reply.into(),
        lease,
        CancellationToken::new(),
        session.revoked.clone(),
        Instant::now() + stream::LIFE,
        Receipt::new(),
    );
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
