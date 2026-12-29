use super::*;
use crate::backups::{ExactStorage, FileProof, StoredObject};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

#[test]
fn locator_encoded_copy_source_escapes_utf8_and_matches_route() {
    let loc = Locator::new("checklist-managed", "staging/id/naïve + file~1._-").unwrap();
    let encoded = loc.encoded_copy_source();
    assert_eq!(
        encoded,
        "checklist-managed/staging/id/na%C3%AFve%20%2B%20file~1._-"
    );
    assert!(loc.route_matches(&format!("/{encoded}")));
    assert!(!loc.route_matches(&encoded));
}

#[tokio::test]
async fn s3_client_read_timeout_aborts_stalled_response_and_copy_timeout_is_adequate() {
    let default_cfg = default_timeout_config();
    assert_eq!(default_cfg.connect_timeout(), Some(Duration::from_secs(3)));
    assert_eq!(default_cfg.read_timeout(), Some(Duration::from_secs(30)));
    assert!(default_cfg.operation_timeout().unwrap() >= Duration::from_secs(300));
    let copy_cfg = copy_timeout_config();
    assert!(copy_cfg.read_timeout().unwrap() >= Duration::from_secs(300));
    assert!(copy_cfg.operation_timeout().unwrap() >= Duration::from_secs(300));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut buf = [0u8; 2048];
        let _ = sock.read(&mut buf).await;
        // Hold the socket open without sending a response to trigger read_timeout.
        tokio::time::sleep(Duration::from_secs(10)).await;
    });
    let endpoint = origin(&format!("http://{addr}")).unwrap();
    let short_read = TimeoutConfig::builder()
        .connect_timeout(Duration::from_secs(3))
        .read_timeout(Duration::from_millis(150))
        .operation_timeout(Duration::from_secs(30))
        .build();
    let s3 = client_with_timeouts(&endpoint, "us-east-1", "k", "s", None, short_read).unwrap();
    let started = std::time::Instant::now();
    let res = s3.head_object().bucket("b").key("k").send().await;
    assert!(res.is_err(), "stalled socket must fail on read_timeout");
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "read_timeout should abort promptly, elapsed {:?}",
        started.elapsed()
    );
    server.abort();
}

struct MockS3 {
    objects: HashMap<String, (Vec<u8>, String, String)>,
    log: Vec<(String, String)>,
}

async fn start_mock_s3(state: Arc<Mutex<MockS3>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((sock, _)) = listener.accept().await {
            tokio::spawn(serve_s3(sock, state.clone()));
        }
    });
    format!("http://{addr}")
}

fn parse_request_head(raw: &[u8]) -> Option<(String, String, HashMap<String, String>)> {
    let head = std::str::from_utf8(raw).ok()?;
    let mut lines = head.split("\r\n");
    let mut parts = lines.next()?.split_whitespace();
    let method = parts.next()?.to_owned();
    let path = parts.next()?.split('?').next()?.to_owned();
    let headers = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_owned()))
        .collect();
    Some((method, path, headers))
}

async fn read_http_request(
    sock: &mut TcpStream,
) -> Option<(String, String, HashMap<String, String>, Vec<u8>)> {
    let (mut raw, mut tmp) = (Vec::new(), [0u8; 4096]);
    let header_end = loop {
        let n = sock.read(&mut tmp).await.ok()?;
        if n == 0 {
            return None;
        }
        raw.extend_from_slice(&tmp[..n]);
        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };
    let (method, path, headers) = parse_request_head(&raw[..header_end])?;
    let content_len: usize = headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let mut body = raw[header_end..].to_vec();
    while body.len() < content_len {
        let n = sock.read(&mut tmp).await.ok()?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&tmp[..n]);
    }
    body.truncate(content_len);
    Some((method, path, headers, body))
}

async fn serve_s3(mut sock: TcpStream, state: Arc<Mutex<MockS3>>) {
    let _ = sock.set_nodelay(true);
    while let Some((method, path, headers, body)) = read_http_request(&mut sock).await {
        let response = handle_s3_request(&state, &method, &path, &headers, body);
        if sock.write_all(&response).await.is_err() {
            break;
        }
    }
}

fn handle_s3_request(
    state: &Arc<Mutex<MockS3>>,
    method: &str,
    path: &str,
    headers: &HashMap<String, String>,
    body: Vec<u8>,
) -> Vec<u8> {
    let mut guard = state.lock().unwrap();
    guard.log.push((method.to_owned(), path.to_owned()));
    match method {
        "HEAD" => match guard.objects.get(path) {
            Some((data, etag, sha)) => format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nETag: {etag}\r\nx-amz-checksum-sha256: {sha}\r\nConnection: keep-alive\r\n\r\n",
                data.len()
            )
            .into_bytes(),
            None => b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: keep-alive\r\n\r\n"
                .to_vec(),
        },
        "GET" => match guard.objects.get(path) {
            Some((data, etag, sha)) => {
                let mut resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nETag: {etag}\r\nx-amz-checksum-sha256: {sha}\r\nConnection: keep-alive\r\n\r\n",
                    data.len()
                )
                .into_bytes();
                resp.extend_from_slice(data);
                resp
            }
            None => b"HTTP/1.1 404 Not Found\r\nContent-Length: 36\r\nConnection: keep-alive\r\n\r\n<Error><Code>NoSuchKey</Code></Error>".to_vec(),
        },
        "PUT" => handle_put(&mut guard, path, headers, body),
        _ => b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: keep-alive\r\n\r\n"
            .to_vec(),
    }
}

fn handle_put(
    guard: &mut MockS3,
    path: &str,
    headers: &HashMap<String, String>,
    body: Vec<u8>,
) -> Vec<u8> {
    if let Some(copy_src) = headers.get("x-amz-copy-source") {
        let src_path = format!("/{copy_src}");
        let Some((data, etag, sha)) = guard.objects.get(&src_path).cloned() else {
            return b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: keep-alive\r\n\r\n"
                .to_vec();
        };
        if headers.get("x-amz-copy-source-if-match") != Some(&etag) {
            return b"HTTP/1.1 412 Precondition Failed\r\nContent-Length: 0\r\nConnection: keep-alive\r\n\r\n".to_vec();
        }
        guard
            .objects
            .insert(path.to_owned(), (data, etag.clone(), sha));
        let xml = format!("<CopyObjectResult><ETag>{etag}</ETag></CopyObjectResult>");
        return format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{xml}",
            xml.len()
        )
        .into_bytes();
    }
    if headers.get("if-none-match").map(String::as_str) == Some("*")
        && guard.objects.contains_key(path)
    {
        return b"HTTP/1.1 412 Precondition Failed\r\nContent-Length: 0\r\nConnection: keep-alive\r\n\r\n".to_vec();
    }
    let proof = FileProof::of(&body);
    let sha = checksum(&proof.sha256);
    let etag = format!("\"etag-{}\"", body.len());
    guard
        .objects
        .insert(path.to_owned(), (body, etag.clone(), sha.clone()));
    format!(
        "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nETag: {etag}\r\nx-amz-checksum-sha256: {sha}\r\nConnection: keep-alive\r\n\r\n"
    )
    .into_bytes()
}

async fn mock_storage(
    initial: HashMap<String, (Vec<u8>, String, String)>,
) -> (Arc<Mutex<MockS3>>, ExactStorage) {
    let state = Arc::new(Mutex::new(MockS3 {
        objects: initial,
        log: Vec::new(),
    }));
    let endpoint = start_mock_s3(state.clone()).await;
    let storage = ExactStorage::connect(&endpoint, "us-east-1", "k", "s", None, "managed").unwrap();
    (state, storage)
}

fn drain_log(state: &Arc<Mutex<MockS3>>) -> Vec<(String, String)> {
    state.lock().unwrap().log.drain(..).collect()
}

#[tokio::test]
async fn exact_storage_copy_local_avoids_pre_copy_get() {
    let payload = b"single-get verified payload".repeat(256);
    let proof = FileProof::of(&payload);
    let initial = HashMap::from([(
        "/managed/src/obj".to_owned(),
        (payload, "\"tag-src\"".to_owned(), checksum(&proof.sha256)),
    )]);
    let (state, storage) = mock_storage(initial).await;

    let src = StoredObject {
        locator: storage.locator("src/obj").unwrap(),
        proof,
    };
    let dst = storage.locator("dst/obj").unwrap();
    storage.ensure_local_copy(&src, dst).await.unwrap();
    assert_eq!(
        drain_log(&state),
        vec![
            ("HEAD".into(), "/managed/dst/obj".into()),
            ("HEAD".into(), "/managed/src/obj".into()),
            ("PUT".into(), "/managed/dst/obj".into()),
            ("GET".into(), "/managed/dst/obj".into()),
        ],
    );

    let bad_src = StoredObject {
        locator: storage.locator("src/obj").unwrap(),
        proof: FileProof {
            bytes: proof.bytes,
            sha256: [0x11; 32],
        },
    };
    let bad_dst = storage.locator("dst/never").unwrap();
    assert!(storage.ensure_local_copy(&bad_src, bad_dst).await.is_err());
    let log = drain_log(&state);
    assert!(!log.iter().any(|(m, _)| m == "GET" || m == "PUT"));
}

#[tokio::test]
async fn exact_storage_ensure_bytes_avoids_duplicate_head() {
    let payload = b"portable export part payload".repeat(128);
    let proof = FileProof::of(&payload);
    let (state, storage) = mock_storage(HashMap::new()).await;
    let export_loc = storage.locator("portable/e/p").unwrap();
    storage
        .ensure_bytes(&export_loc, &payload, proof)
        .await
        .unwrap();
    assert_eq!(
        drain_log(&state),
        vec![("PUT".into(), "/managed/portable/e/p".into())],
    );
    storage
        .ensure_bytes(&export_loc, &payload, proof)
        .await
        .unwrap();
    assert_eq!(
        drain_log(&state),
        vec![
            ("PUT".into(), "/managed/portable/e/p".into()),
            ("GET".into(), "/managed/portable/e/p".into()),
        ]
    );
}

async fn mock_maintenance(
    initial: HashMap<String, (Vec<u8>, String, String)>,
) -> (Arc<Mutex<MockS3>>, Maintenance) {
    let state = Arc::new(Mutex::new(MockS3 {
        objects: initial,
        log: Vec::new(),
    }));
    let endpoint = start_mock_s3(state.clone()).await;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://postgres@127.0.0.1:1/unused")
        .unwrap();
    let buckets = BucketNames::new("checklist-managed", "checklist-exports").unwrap();
    let maintenance = Maintenance::new(
        MaintenanceEndpoint {
            url: &endpoint,
            region: "us-east-1",
            key: "k",
            secret: "s",
            ca: None,
        },
        buckets,
        pool,
    )
    .unwrap();
    (state, maintenance)
}

#[tokio::test]
async fn maintenance_finalize_with_head_avoids_pre_copy_get_and_guards_destination() {
    let payload = b"HEAD-only finalized managed object bytes".repeat(128);
    let proof = FileProof::of(&payload);
    let obj_proof = ObjectProof::from(proof);
    let upload_id = uuid::Uuid::new_v4();
    let staging = Locator::new("checklist-managed", &format!("staging/{upload_id}/file")).unwrap();
    let final_key = Locator::new(
        "checklist-managed",
        "projects/p/tickets/t/attachment/s/v1/file",
    )
    .unwrap();
    let staged_path = format!("/{}", staging.encoded_copy_source());
    let final_path = format!("/{}", final_key.encoded_copy_source());
    let initial = HashMap::from([(
        staged_path.clone(),
        (
            payload.clone(),
            "\"tag-staged\"".to_owned(),
            checksum(&proof.sha256),
        ),
    )]);
    let (state, maintenance) = mock_maintenance(initial).await;

    let head = maintenance
        .copy_staged_with_head(&staging, &final_key, &obj_proof, 32)
        .await
        .unwrap();
    assert_eq!(head, payload[..32]);
    assert_eq!(
        drain_log(&state),
        vec![
            ("HEAD".into(), staged_path.clone()),
            ("HEAD".into(), final_path.clone()),
            ("PUT".into(), final_path.clone()),
            ("GET".into(), final_path.clone()),
        ],
    );
    assert_finalize_guards(&maintenance, &state, &staging, &final_key, &obj_proof).await;
}

async fn assert_finalize_guards(
    maintenance: &Maintenance,
    state: &Arc<Mutex<MockS3>>,
    staging: &Locator,
    final_key: &Locator,
    obj_proof: &ObjectProof,
) {
    let staged_path = format!("/{}", staging.encoded_copy_source());
    let final_path = format!("/{}", final_key.encoded_copy_source());
    assert_eq!(
        maintenance
            .copy_staged_with_head(staging, final_key, obj_proof, 32)
            .await,
        Err(Error::Conflict)
    );
    assert_eq!(
        drain_log(state),
        vec![
            ("HEAD".into(), staged_path.clone()),
            ("HEAD".into(), final_path),
        ],
    );
    let wrong_proof = ObjectProof {
        bytes: obj_proof.bytes,
        sha256: [0x22; 32],
    };
    let fresh_final = Locator::new(
        "checklist-managed",
        "projects/p/tickets/t/attachment/s/v2/file",
    )
    .unwrap();
    assert_eq!(
        maintenance
            .copy_staged_with_head(staging, &fresh_final, &wrong_proof, 32)
            .await,
        Err(Error::Unverified)
    );
    assert_eq!(drain_log(state), vec![("HEAD".into(), staged_path)]);
}
