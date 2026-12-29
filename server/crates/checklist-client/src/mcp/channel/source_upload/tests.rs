use super::{CaptureFailure, Digest, SOURCE_LIMIT, StagedCapture, StagedFile};
use serde_json::json;
use std::{fs::File, io::Seek, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
    sync::Semaphore,
    time::timeout,
};

const FIXTURE: &[u8] = include_bytes!("archive.fixture");

#[tokio::test]
async fn source_publication_retries_with_the_same_admitted_commit() {
    use crate::commands::mcp::tests::upload_retry::{PROOF, fake_server};
    use tokio::time::Instant;
    use uuid::Uuid;

    let command = Uuid::new_v4();
    let upload = Uuid::new_v4().to_string();
    let published = json!({"state":"published","upload_id":upload});
    let (session, requests) = fake_server(vec![
        (
            "200 OK",
            json!({"command_id":command,"command_admission":PROOF}),
        ),
        (
            "409 Conflict",
            json!({"error":{"code":"OBJECT_TRANSFER_IN_FLIGHT"}}),
        ),
        (
            "200 OK",
            json!({"command_id":command,"command_outcome":"succeeded","data":published}),
        ),
    ])
    .await;
    let mut live = async |_| Ok(None);
    let mut binding = super::super::LiveBinding::new(None, &mut live);
    let deadline = Instant::now() + Duration::from_secs(5);
    let commit = super::UploadCommit::prepare(&session, &upload, &mut binding)
        .await
        .unwrap();
    let result = commit
        .publish(&session, "project", deadline, &mut binding)
        .await
        .unwrap_or_else(|_| panic!("source publication failed"));
    assert_eq!(result, published);
    let requests = requests.await.unwrap();
    assert_eq!(requests[0].path, "/v1/command-admissions");
    let path = format!("/v1/projects/project/uploads/{upload}/commit");
    for request in &requests[1..] {
        assert_eq!(request.path, path);
        assert_eq!(request.body, json!({}));
        assert!(
            request
                .headers
                .contains(&format!("checklist-command-id: {command}\r\n"))
        );
        assert!(
            request
                .headers
                .contains(&format!("checklist-command-admission: {PROOF}\r\n"))
        );
    }
}

#[tokio::test]
async fn put_refusal_reports_status_without_a_command_id() {
    let mut live = |_| std::future::ready(Ok(None));
    let mut binding = super::super::LiveBinding::new(None, &mut live);
    let (request, server) = refusal_response("429 Too Many Requests", "FIXTURE").await;
    let failure = super::send_put(request, "ASSET_UPLOAD_REFUSED", &mut binding)
        .await
        .err()
        .unwrap();
    server.await.unwrap();
    let reply = super::super::source::failure_reply(json!(1), failure);
    let data = &reply["result"]["structuredContent"];
    assert_eq!(data["error"]["code"], "ASSET_UPLOAD_REFUSED");
    assert_eq!(data["error"]["http_status"], 429);
    assert!(data.get("command_outcome").is_none());
}

#[tokio::test]
async fn upload_session_refusal_fences_the_broker_but_project_refusal_does_not() {
    use crate::commands::{Error, read_issuer_reply};
    use reqwest::StatusCode;

    let mut live = |_| std::future::ready(Ok(None));
    let mut binding = super::super::LiveBinding::new(None, &mut live);
    let (request, server) = refusal_response("403 Forbidden", "NOT_AUTHORIZED").await;
    let reply = binding.send(read_issuer_reply(request)).await.unwrap();
    server.await.unwrap();
    assert_eq!(reply["error"]["code"], "NOT_AUTHORIZED");
    assert!(binding.verify().await.is_ok());

    let (request, server) = refusal_response("401 Unauthorized", "UNAUTHENTICATED").await;
    let refused = binding.send(read_issuer_reply(request)).await;
    server.await.unwrap();
    assert!(matches!(
        refused,
        Err(Error::Http(StatusCode::UNAUTHORIZED))
    ));
    assert!(binding.verify().await.is_err());
}

async fn refusal_response(
    status: &'static str,
    code: &'static str,
) -> (reqwest::RequestBuilder, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/fixture", listener.local_addr().unwrap());
    let _ = rustls::crypto::ring::default_provider().install_default();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let handle = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut stream = BufReader::new(socket);
        let mut line = String::new();
        assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
        let body = json!({"error":{"code":code}}).to_string();
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream
            .get_mut()
            .write_all(response.as_bytes())
            .await
            .unwrap();
    });
    (client.post(url), handle)
}

#[tokio::test]
async fn staged_upload_streams_exact_bytes_and_length() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/archive", listener.local_addr().unwrap());
    let file = File::open(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/mcp/channel/source_upload/archive.fixture"
    ))
    .unwrap();
    let mut offset_probe = file.try_clone().unwrap();
    let digest = Digest::hash(FIXTURE);
    let details = json!({"bytes": FIXTURE.len(), "archive_sha256": digest});
    let capacity = Arc::new(Semaphore::new(1));
    let file = StagedFile::new(file, Arc::clone(&capacity).try_acquire_owned().unwrap());
    let staged = StagedCapture::from_file(file, details)
        .unwrap_or_else(|_| panic!("fixture did not match its staging metadata"));
    let _ = rustls::crypto::ring::default_provider().install_default();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let (put, _) = staged.into_upload(client.put(url));
    let request = put.build().unwrap();
    assert!(capacity.try_acquire().is_err());
    let offset_before_send = offset_probe.stream_position().unwrap();
    let streamed = request.body().is_some_and(|body| body.as_bytes().is_none());

    let (response, ()) = timeout(Duration::from_secs(5), async {
        tokio::join!(client.execute(request), receive_upload(listener))
    })
    .await
    .expect("loopback upload timed out");

    assert_eq!(response.unwrap().status(), reqwest::StatusCode::NO_CONTENT);
    assert!(
        timeout(Duration::from_secs(5), capacity.acquire())
            .await
            .is_ok()
    );
    assert_eq!(offset_before_send, 0, "archive was read before sending");
    assert!(streamed, "PUT body was buffered");
}

async fn receive_upload(listener: TcpListener) {
    let (socket, _) = listener.accept().await.unwrap();
    let mut stream = BufReader::with_capacity(128, socket);
    let mut headers = String::new();
    let mut bounded = (&mut stream).take(1024);
    loop {
        let start = headers.len();
        assert_ne!(bounded.read_line(&mut headers).await.unwrap(), 0);
        if &headers[start..] == "\r\n" {
            break;
        }
    }
    assert_eq!(headers.lines().next(), Some("PUT /archive HTTP/1.1"));
    let headers = headers.to_ascii_lowercase();
    let length = format!("content-length: {}", FIXTURE.len());
    assert!(headers.lines().any(|line| line == length));
    assert!(!headers.contains("transfer-encoding:"));

    let mut chunk = [0; 16];
    for expected in FIXTURE.chunks(chunk.len()) {
        let bytes = &mut chunk[..expected.len()];
        stream.read_exact(bytes).await.unwrap();
        assert_eq!(bytes, expected);
    }
    stream
        .get_mut()
        .write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
}

/// A sparse archive of `size` bytes. The path is removed at once; the handle
/// keeps the file, so the test writes no real data to the disk.
fn sparse_archive(size: u64) -> File {
    let path =
        std::env::temp_dir().join(format!("checklist-source-limit-{}", uuid::Uuid::new_v4()));
    let file = File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&path)
        .unwrap();
    std::fs::remove_file(&path).unwrap();
    file.set_len(size).unwrap();
    file
}

fn stage_sparse(size: u64) -> Result<StagedCapture, CaptureFailure> {
    let details = json!({"bytes": size, "archive_sha256": Digest::hash(b"fixture")});
    let permit = Arc::new(Semaphore::new(1)).try_acquire_owned().unwrap();
    StagedCapture::from_file(StagedFile::new(sparse_archive(size), permit), details)
}

#[test]
fn source_limit_is_one_gibibyte() {
    assert_eq!(SOURCE_LIMIT, 1_073_741_824);
    for size in [600 * 1024 * 1024, SOURCE_LIMIT] {
        let staged = stage_sparse(size).unwrap_or_else(|_| panic!("{size} bytes refused"));
        assert_eq!(staged.size, size);
    }
    let err = stage_sparse(SOURCE_LIMIT + 1).err().expect("oversize refused");
    match err {
        CaptureFailure::RefusedDetailed {
            code,
            message,
            details,
        } => {
            assert_eq!(code, "SOURCE_LIMIT_EXCEEDED");
            assert!(message.contains("archive_bytes"));
            assert_eq!(details["dimension"], "archive_bytes");
            assert_eq!(details["unit"], "bytes");
            assert_eq!(details["measured"], SOURCE_LIMIT + 1);
            assert_eq!(details["limit"], SOURCE_LIMIT);
            assert!(details["next_action"].as_str().unwrap().contains("include_paths"));
        }
        _ => panic!("expected detailed SOURCE_LIMIT_EXCEEDED refusal"),
    }
}
