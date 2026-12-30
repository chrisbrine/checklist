//! CL-623: a lease for part of an object carries `chunk_sha256`, the digest of
//! its byte range read from the object backend. When that read fails, the
//! stored lease is replayable, and the replay must leave exactly one download
//! grant on the hold.

use super::*;
use axum::{
    Router,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use std::sync::atomic::{AtomicBool, Ordering};

/// The seeded attachment's bytes (`sha256('signed')` in the seed).
const BYTES: &[u8] = b"signed";

fn ranged_args() -> Value {
    json!({"attachment_id":ATTACHMENT,"representation":"original","offset":0,"length":3})
}

fn requested_range(headers: &HeaderMap) -> Option<(usize, usize)> {
    let range = headers.get(header::RANGE)?.to_str().ok()?;
    let (start, end) = range.strip_prefix("bytes=")?.split_once('-')?;
    Some((start.parse().ok()?, end.parse().ok()?))
}

/// Answers 503 until `up` is set, then serves the requested byte range.
async fn serve_range(State(up): State<Arc<AtomicBool>>, headers: HeaderMap) -> Response {
    if !up.load(Ordering::SeqCst) {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let Some((start, end)) = requested_range(&headers).filter(|(_, end)| *end < BYTES.len()) else {
        return StatusCode::RANGE_NOT_SATISFIABLE.into_response();
    };
    let content_range = format!("bytes {start}-{end}/{}", BYTES.len());
    let body = BYTES[start..=end].to_vec();
    (
        StatusCode::PARTIAL_CONTENT,
        [(header::CONTENT_RANGE, content_range)],
        body,
    )
        .into_response()
}

async fn range_backend(up: Arc<AtomicBool>) -> String {
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let address = listener.local_addr().unwrap();
    let app = Router::new().fallback(serve_range).with_state(up);
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{address}")
}

#[checklist_test_pg::pg_test]
async fn a_replay_after_a_failed_range_digest_leaves_one_download_grant() {
    let up = Arc::new(AtomicBool::new(false));
    let backend = range_backend(up.clone()).await;
    let harness = Harness::build(Some(&backend), ranged_args()).await;
    let signed = harness.sign().await;
    let command = signed.mutation().command_id.to_owned();

    let refused = harness.read(&signed).await.unwrap_err();
    assert_eq!(refused.code, "RECEIPT_UNAVAILABLE");
    assert_eq!(refused.command, Some((command.clone(), "unknown")));
    assert_eq!(refused.details["replayable"], true);
    assert_eq!(refused.details["cause"], "OBJECT_STORE_UNAVAILABLE");
    assert_eq!(refused.details["read_hold_id"], harness.hold().await);
    assert_eq!((harness.leases().await, harness.grants().await), (1, 0));

    up.store(true, Ordering::SeqCst);
    let replayed = harness.read(&signed).await.unwrap();
    harness.assert_signed_download(&replayed, &command).await;
    let digest: String = sqlx::query_scalar("SELECT encode(sha256('sig'),'hex')")
        .fetch_one(&harness.fixture.pool)
        .await
        .unwrap();
    assert_eq!(replayed["data"]["chunk_sha256"], digest);
    assert_eq!(
        (
            replayed["data"]["offset"].clone(),
            replayed["data"]["length"].clone()
        ),
        (json!(0), json!(3))
    );
    assert_eq!(harness.grants().await, 1);
}
