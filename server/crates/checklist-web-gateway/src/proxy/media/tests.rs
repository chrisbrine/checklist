use super::{
    BAD_GATEWAY, output,
    request::{MediaRequest, Range, range_error},
    signed, stage,
};
use axum::{
    body::Body,
    http::{HeaderMap, Request, StatusCode, header},
};
use checklist_domain::browser_media::{
    Lease, MAX_RANGE, Representation, Resolved, Selector, Transfer,
};
use checklist_domain::browser_selector;
use std::sync::Arc;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::Semaphore,
};

#[test]
fn ranges_are_normalized_or_refused_with_exact_extent() {
    let mut headers = HeaderMap::new();
    let size = MAX_RANGE * 2;
    headers.insert(header::RANGE, "bytes=20-".parse().unwrap());
    assert_eq!(
        Range::parse(&headers, size).unwrap(),
        Some(Range {
            start: 20,
            end: 19 + MAX_RANGE
        })
    );
    for raw in [
        "bytes=-25",
        "bytes=1-0",
        "bytes=1-5,6-9",
        "bytes=18446744073709551616-",
        "bytes=16777216-",
    ] {
        headers.insert(header::RANGE, raw.parse().unwrap());
        assert_eq!(
            Range::parse(&headers, size),
            Err(StatusCode::RANGE_NOT_SATISFIABLE)
        );
    }
    headers.append(header::RANGE, "bytes=0-".parse().unwrap());
    assert!(Range::parse(&headers, size).is_err());
    let response = range_error(size);
    assert_eq!(response.status(), StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(
        response.headers()[header::CONTENT_RANGE],
        format!("bytes */{size}")
    );
}

#[test]
fn exact_media_navigation_and_magic_are_required() {
    let path = format!(
        "/v1/web/projects/p1_61/tickets/t/attachments/a/original?object_version=1&sha256={}",
        "a".repeat(64)
    );
    let parts = |path: &str, dest: &str, mode: &str| {
        Request::builder()
            .uri(path)
            .header("sec-fetch-dest", dest)
            .header("sec-fetch-mode", mode)
            .body(Body::empty())
            .unwrap()
            .into_parts()
            .0
    };
    assert!(MediaRequest::parse(&parts(&path, "video", "no-cors")).is_ok());
    assert!(MediaRequest::parse(&parts(&path, "document", "navigate")).is_err());
    assert!(
        MediaRequest::parse(&parts(
            &format!("{path}&download=1"),
            "document",
            "navigate"
        ))
        .is_ok()
    );
    assert!(
        MediaRequest::parse(&parts(
            &format!("{path}&download=1&download=1"),
            "document",
            "navigate"
        ))
        .is_err()
    );
    assert!(output::format_matches(
        "video/mp4",
        b"\x00\x00\x00\x18ftypiso2"
    ));
    assert!(!output::format_matches(
        "image/png",
        b"<svg onload='throw 1'>"
    ));
    assert!(!output::format_matches("application/pdf", b"%PDF-1.2"));
}

#[tokio::test]
async fn upstream_status_range_and_body_require_exact_integrity() {
    let exact = Range { start: 0, end: 3 };
    let lease = range_lease();
    let wrong_status =
        http(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\ntest").await;
    assert_eq!(
        signed::check_response(&wrong_status, &lease, Some(exact)),
        Err(BAD_GATEWAY)
    );
    let wrong_range = http(b"HTTP/1.1 206 Partial Content\r\nContent-Length: 4\r\nContent-Range: bytes 1-4/5\r\nConnection: close\r\n\r\ntest").await;
    assert_eq!(
        signed::check_response(&wrong_range, &lease, Some(exact)),
        Err(BAD_GATEWAY)
    );

    let scratch = std::path::PathBuf::from("/workspaces/.trash")
        .join(format!("checklist-m3-spool-{}", uuid::Uuid::new_v4()));
    let spool = stage::Spool::open(&scratch).unwrap();
    let good = b"HTTP/1.1 206 Partial Content\r\nContent-Length: 4\r\nContent-Range: bytes 0-3/5\r\nConnection: close\r\n\r\ntest";
    let reply = http(good).await;
    assert!(signed::check_response(&reply, &lease, Some(exact)).is_ok());
    let mut verified = stage::verify(reply, &lease, Some(exact), &spool, permit())
        .await
        .unwrap();
    assert_eq!(verified.next().await.unwrap().unwrap(), "test");
    for wrong in [&good[..good.len() - 1], &good[..good.len() - 4]] {
        let reply = http(wrong).await;
        assert!(
            stage::verify(reply, &lease, Some(exact), &spool, permit())
                .await
                .is_err()
        );
    }
    let reply = http(good).await;
    let mut mismatch = lease;
    mismatch.chunk_sha256 = Some("0".repeat(64));
    assert!(
        stage::verify(reply, &mismatch, Some(exact), &spool, permit())
            .await
            .is_err()
    );
    assert_eq!(std::fs::read_dir(scratch).unwrap().count(), 0);
}

fn permit() -> tokio::sync::OwnedSemaphorePermit {
    Arc::new(Semaphore::new(4))
        .try_acquire_many_owned(4)
        .unwrap()
}

fn attachment_selector(attachment_id: &str) -> Selector {
    Selector::Attachment {
        project_id: browser_selector::encode("project").unwrap(),
        ticket_id: "ticket".into(),
        attachment_id: attachment_id.into(),
        representation: Representation::Original,
        object_version: 1,
        sha256: "a".repeat(64),
    }
}

#[test]
fn leases_bind_selector_object_and_signed_grant() {
    let mut lease = range_lease();
    let selector = attachment_selector("attachment");
    let resolved = Resolved {
        size: lease.size,
        content_type: "video/mp4".into(),
        representation: Representation::Original,
        filename: "file.mp4".into(),
    };
    let range = Some(Range { start: 0, end: 3 });
    assert!(signed::check_lease(&lease, &selector, &resolved, range).is_ok());
    assert!(signed::check_lease(&lease, &attachment_selector("other"), &resolved, range).is_err());
    lease.object_id = uuid::Uuid::nil();
    assert!(signed::check_lease(&lease, &selector, &resolved, range).is_err());
    lease.object_id = uuid::Uuid::new_v4();
    lease.grant_id = uuid::Uuid::new_v4();
    assert!(signed::check_lease(&lease, &selector, &resolved, range).is_err());
}

fn range_lease() -> Lease {
    use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339};
    let grant_id = uuid::Uuid::new_v4();
    let expires = (OffsetDateTime::now_utc() + Duration::seconds(25))
        .format(&Rfc3339)
        .unwrap();
    Lease {
        selector: attachment_selector("attachment"),
        object_id: uuid::Uuid::new_v4(),
        grant_id,
        object_version: 1,
        size: 5,
        representation: Representation::Original,
        content_type: "video/mp4".to_owned(),
        sha256: "a".repeat(64),
        offset: 0,
        length: 4,
        eof: false,
        format_prefix: None,
        chunk_sha256: Some(
            "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08".to_owned(),
        ),
        hold_id: uuid::Uuid::new_v4().to_string(),
        expires_at: expires.to_owned(),
        transfer: Transfer {
            url: String::new(),
            headers: [("x-checklist-grant".into(), grant_id.to_string())].into(),
            expires_at: expires,
        },
        release_secret: String::new(),
    }
}

async fn serve_http_raw(chunks: Vec<Vec<u8>>) -> reqwest::Response {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let _ = socket.read(&mut [0; 1024]).await.unwrap();
        for piece in chunks {
            socket.write_all(&piece).await.unwrap();
        }
        socket.shutdown().await.unwrap();
    });
    let _ = rustls::crypto::ring::default_provider().install_default();
    reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(format!("http://{address}/"))
        .send()
        .await
        .unwrap()
}

async fn http(bytes: &[u8]) -> reqwest::Response {
    serve_http_raw(vec![bytes.to_vec()]).await
}

#[tokio::test]
async fn whole_reads_are_staged_before_use_and_spool_files_stay_unnamed() {
    let mut lease = range_lease();
    lease.size = lease.length;
    lease.eof = true;
    lease.sha256 = lease.chunk_sha256.take().unwrap();
    let path = std::path::PathBuf::from("/workspaces/.trash")
        .join(format!("checklist-m3-whole-spool-{}", uuid::Uuid::new_v4()));
    let spool = stage::Spool::open(&path).unwrap();
    let response =
        http(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\ntest").await;
    assert!(signed::check_response(&response, &lease, None).is_ok());
    let mut verified = stage::verify(response, &lease, None, &spool, permit())
        .await
        .unwrap();
    assert_eq!(std::fs::read_dir(&path).unwrap().count(), 0);
    assert_eq!(verified.next().await.unwrap().unwrap(), "test");
    assert!(verified.next().await.unwrap().is_none());
}

fn install_fixture_guard(
    addr: std::net::SocketAddr,
    queue: &Arc<Semaphore>,
) -> (uuid::Uuid, uuid::Uuid, super::control::Guard) {
    let api = Arc::new(crate::upstream::fixture(addr));
    let (issuer, hold) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
    let lease = serde_json::json!({"hold_id":hold,"release_secret":"A".repeat(43)});
    let control = super::control::Control {
        api: &api,
        session: "fixture-session",
        token: "fixture-token",
    };
    let guard =
        super::control::Guard::install(&control, queue, &issuer.to_string(), "p1_61", &lease)
            .unwrap();
    (issuer, hold, guard)
}

#[tokio::test]
async fn abort_releases_the_hold_with_only_its_private_secret() {
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let queue = Arc::new(Semaphore::new(8));
    let (issuer, hold, guard) = install_fixture_guard(socket.local_addr().unwrap(), &queue);
    let delivery = tokio::spawn(async move {
        let _hold = guard;
        std::future::pending::<()>().await;
    });
    delivery.abort();
    assert!(delivery.await.unwrap_err().is_cancelled());
    let request = tokio::time::timeout(std::time::Duration::from_secs(2), capture_release(socket))
        .await
        .unwrap();
    assert!(request.starts_with("POST /v1/web/media/release HTTP/1.1\r\n"));
    assert!(request.contains(&format!(
        "x-checklist-release-secret: {}\r\n",
        "A".repeat(43)
    )));
    assert!(!request.contains("authorization:"));
    assert!(request.contains(&issuer.to_string()) && request.contains(&hold.to_string()));
}

async fn capture_release(socket: TcpListener) -> String {
    let (mut peer, _) = socket.accept().await.unwrap();
    let mut request = Vec::new();
    loop {
        let mut buffer = [0; 1024];
        let received = peer.read(&mut buffer).await.unwrap();
        assert_ne!(received, 0);
        request.extend_from_slice(&buffer[..received]);
        if request.ends_with(b"}") {
            break;
        }
    }
    peer.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    String::from_utf8(request).unwrap()
}

#[tokio::test]
async fn buffered_spool_writes_preserve_multi_chunk_payload_and_digest() {
    use ring::digest;
    let payload: Vec<u8> = (0..200_000usize).map(|i| (i % 251) as u8).collect();
    let hex_digest: String = digest::digest(&digest::SHA256, &payload)
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let mut lease = range_lease();
    lease.size = payload.len() as u64;
    lease.length = payload.len() as u64;
    lease.eof = true;
    lease.chunk_sha256 = None;
    lease.sha256 = hex_digest;

    let response = chunked_http(&payload, 1024).await;
    let scratch = std::path::PathBuf::from("/workspaces/.trash")
        .join(format!("checklist-cl1000-spool-{}", uuid::Uuid::new_v4()));
    let spool = stage::Spool::open(&scratch).unwrap();
    let mut verified = stage::verify(response, &lease, None, &spool, permit())
        .await
        .unwrap();
    let mut out = Vec::with_capacity(payload.len());
    while let Some(chunk) = verified.next().await.unwrap() {
        out.extend_from_slice(&chunk);
    }
    assert_eq!(out, payload);
    assert_eq!(std::fs::read_dir(scratch).unwrap().count(), 0);
}

async fn chunked_http(payload: &[u8], chunk_size: usize) -> reqwest::Response {
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        payload.len()
    );
    let mut chunks = vec![head.into_bytes()];
    chunks.extend(payload.chunks(chunk_size).map(<[u8]>::to_vec));
    serve_http_raw(chunks).await
}

#[tokio::test]
async fn guard_drop_waits_for_busy_release_queue_instead_of_dropping_hold() {
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let queue = Arc::new(Semaphore::new(1));
    let busy = queue.clone().acquire_owned().await.unwrap();
    let (_issuer, hold, guard) = install_fixture_guard(socket.local_addr().unwrap(), &queue);
    drop(guard);
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    drop(busy);
    let request = tokio::time::timeout(std::time::Duration::from_secs(2), capture_release(socket))
        .await
        .unwrap();
    assert!(request.starts_with("POST /v1/web/media/release HTTP/1.1\r\n"));
    assert!(request.contains(&hold.to_string()));
}

#[test]
fn response_bytes_extracts_content_length_for_media_receipts() {
    let response = axum::http::Response::builder()
        .header(header::CONTENT_LENGTH, "4096")
        .body(Body::empty())
        .unwrap();
    assert_eq!(super::response_bytes(&response), 4096);
    let missing = axum::http::Response::new(Body::empty());
    assert_eq!(super::response_bytes(&missing), 0);
}
