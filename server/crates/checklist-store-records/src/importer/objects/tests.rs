use super::*;

#[test]
fn multipart_create_without_saved_id_blocks_key_reuse() {
    assert!(require_known_upload(None).is_ok());
    assert!(require_known_upload(Some("known-upload-id")).is_ok());
    assert!(matches!(
        require_known_upload(Some(MULTIPART_PENDING)),
        Err(Error::Unproved(_))
    ));
}

use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    task::JoinHandle,
};

async fn replies(responses: &[&'static str]) -> (ImportStorage, JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let storage = ImportStorage::connect(
        &endpoint,
        "garage",
        "test-key",
        "test-secret",
        None,
        "fixture",
    )
    .unwrap();
    let responses = responses.to_vec();
    let requests = tokio::spawn(async move {
        let mut requests = Vec::new();
        for reply in responses {
            let (socket, _) = listener.accept().await.unwrap();
            let mut socket = BufReader::new(socket);
            let mut line = String::new();
            socket.read_line(&mut line).await.unwrap();
            requests.push(line);
            requests
                .last_mut()
                .unwrap()
                .push_str(&payload(&mut socket).await);
            socket.write_all(reply.as_bytes()).await.unwrap();
        }
        requests
    });
    (storage, requests)
}

async fn payload(socket: &mut BufReader<TcpStream>) -> String {
    let mut size = 0;
    loop {
        let mut header = String::new();
        assert!(socket.read_line(&mut header).await.unwrap() > 0);
        if header == "\r\n" {
            break;
        }
        if let Some(length) = header.to_ascii_lowercase().strip_prefix("content-length:") {
            size = length.trim().parse().unwrap();
        }
    }
    let mut body = vec![0; size];
    socket.read_exact(&mut body).await.unwrap();
    String::from_utf8(body).unwrap()
}

const BUSY: &str =
    "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
const PUT_OK: &str =
    "HTTP/1.1 200 OK\r\nETag: fixture\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";

#[tokio::test]
async fn small_put_retries_identical_request_after_503() {
    let (storage, requests) = replies(&[BUSY, PUT_OK]).await;
    let path = Path::parse("fixture-object").unwrap();
    storage
        .put(&path, b"same bytes".to_vec(), "small object upload")
        .await
        .unwrap();
    let requests = requests.await.unwrap();
    assert_eq!(requests[0], requests[1]);
    assert!(requests[0].starts_with("PUT ") && requests[0].ends_with("same bytes"));
}

const HEAD_OK: &str = concat!(
    "HTTP/1.1 200 OK\r\nETag: fixture\r\n",
    "Last-Modified: Sun, 06 Nov 1994 08:49:37 GMT\r\n",
    "Content-Length: 10\r\nConnection: close\r\n\r\n"
);
const GET_OK: &str = concat!(
    "HTTP/1.1 200 OK\r\nETag: fixture\r\n",
    "Last-Modified: Sun, 06 Nov 1994 08:49:37 GMT\r\n",
    "Content-Length: 10\r\nConnection: close\r\n\r\nsame bytes"
);
const GET_TRUNCATED: &str = concat!(
    "HTTP/1.1 200 OK\r\nETag: fixture\r\n",
    "Last-Modified: Sun, 06 Nov 1994 08:49:37 GMT\r\n",
    "Content-Length: 10\r\nConnection: close\r\n\r\nsame"
);
const GET_PARTIAL: &str = concat!(
    "HTTP/1.1 206 Partial Content\r\nETag: fixture\r\n",
    "Last-Modified: Sun, 06 Nov 1994 08:49:37 GMT\r\n",
    "Content-Length: 10\r\nContent-Range: bytes 0-9/10\r\nConnection: close\r\n\r\nsame bytes"
);
const REFUSED: &str =
    "HTTP/1.1 403 Forbidden\r\nContent-Length: 12\r\nConnection: close\r\n\r\nprivate-body";
const MISSING: &str = "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";

#[tokio::test]
async fn namespace_put_retries_same_token() {
    let (storage, requests) = replies(&[BUSY, PUT_OK]).await;
    let path = storage.path("fixture-namespace").unwrap();
    storage
        .put(&path, b"token bytes".to_vec(), "namespace upload")
        .await
        .unwrap();
    let requests = requests.await.unwrap();
    assert_eq!(requests[0], requests[1]);
    assert!(requests[0].ends_with("token bytes"));
}

#[tokio::test]
async fn head_retries_and_missing_is_authoritative() {
    let (storage, requests) = replies(&[BUSY, HEAD_OK, MISSING]).await;
    let path = storage.path("fixture-object").unwrap();
    assert!(!storage.absent(&path).await.unwrap());
    assert!(storage.absent(&path).await.unwrap());
    let requests = requests.await.unwrap();
    assert!(requests.iter().all(|value| value.starts_with("HEAD ")));
    assert_eq!(requests[0], requests[1]);
}

#[tokio::test]
async fn get_retries_whole_object_after_status_and_body_failures() {
    let (storage, requests) = replies(&[BUSY, GET_TRUNCATED, GET_OK]).await;
    let path = storage.path("fixture-object").unwrap();
    storage
        .read(&path, FileProof::of(b"same bytes"))
        .await
        .unwrap();
    let requests = requests.await.unwrap();
    assert_eq!(requests, vec![requests[0].clone(); 3]);
    assert!(requests[0].starts_with("GET "));
}

#[tokio::test]
async fn readback_refuses_wrong_digest_and_partial_response() {
    let (storage, requests) = replies(&[BUSY, GET_OK, GET_PARTIAL]).await;
    let path = storage.path("fixture-object").unwrap();
    assert_eq!(
        storage.read(&path, FileProof::of(b"diff bytes")).await,
        Err(Error::ObjectStep {
            step: "object readback",
            reason: "length or digest unproved",
            status: Some(200),
            retries: 1
        })
    );
    assert_eq!(
        storage.read(&path, FileProof::of(b"same bytes")).await,
        Err(Error::ObjectStep {
            step: "object readback",
            reason: "invalid response",
            status: Some(206),
            retries: 0
        })
    );
    assert_eq!(requests.await.unwrap().len(), 3);
}

#[tokio::test]
async fn multipart_part_retries_identical_upload_id_index_and_bytes() {
    let (storage, requests) = replies(&[BUSY, PUT_OK]).await;
    let path = storage.path("fixture-object").unwrap();
    storage
        .part(&path, &"fixture-id".to_owned(), 2, b"same bytes".to_vec())
        .await
        .unwrap();
    let requests = requests.await.unwrap();
    assert_eq!(requests[0], requests[1]);
    assert!(requests[0].contains("uploadId=fixture-id"));
    assert!(requests[0].contains("partNumber=3"));
    assert!(requests[0].ends_with("same bytes"));
}

#[tokio::test]
async fn multipart_changes_do_not_retry() {
    let (storage, requests) = replies(&[BUSY, BUSY, BUSY, MISSING]).await;
    let path = storage.path("fixture-object").unwrap();
    let id = "fixture-id".to_owned();
    let create = storage.create(&path).await.unwrap_err();
    let complete = storage
        .complete(
            &path,
            &id,
            vec![PartId {
                content_id: "fixture-tag".into(),
            }],
        )
        .await
        .unwrap_err();
    let abort = storage.abort(&path, &id).await.unwrap_err();
    storage.abort(&path, &id).await.unwrap();
    for (step, error) in [("create", create), ("complete", complete), ("abort", abort)] {
        assert_eq!(
            error,
            Error::ObjectStep {
                step,
                reason: "HTTP response",
                status: Some(503),
                retries: 0
            }
        );
    }
    let requests = requests.await.unwrap();
    assert!(requests[0].starts_with("POST ") && requests[0].contains("uploads"));
    assert!(requests[1].starts_with("POST ") && requests[1].contains("uploadId="));
    assert_eq!(requests[2], requests[3]);
}

#[tokio::test]
async fn put_stops_on_permanent_status_and_redacts_provider_detail() {
    let (storage, requests) = replies(&[REFUSED]).await;
    let path = storage.path("private-object-name").unwrap();
    let failure = storage
        .put(&path, b"payload".to_vec(), "small object upload")
        .await
        .unwrap_err();
    assert_eq!(
        failure,
        Error::ObjectStep {
            step: "small object upload",
            reason: "refused",
            status: Some(403),
            retries: 0
        }
    );
    let printed = format!("{failure:?} {failure}");
    for private in [
        "private-object-name",
        "private-body",
        "test-key",
        "test-secret",
    ] {
        assert!(!printed.contains(private));
    }
    assert_eq!(requests.await.unwrap().len(), 1);
}

#[tokio::test]
async fn put_returns_status_after_three_retries() {
    let (storage, requests) = replies(&[BUSY; 4]).await;
    let path = storage.path("fixture-object").unwrap();
    let error = storage
        .put(&path, b"payload".to_vec(), "small object upload")
        .await
        .unwrap_err();
    assert_eq!(
        error,
        Error::ObjectStep {
            step: "small object upload",
            reason: "HTTP response",
            status: Some(503),
            retries: 3
        }
    );
    let requests = requests.await.unwrap();
    assert_eq!(requests, vec![requests[0].clone(); 4]);
}

#[tokio::test]
async fn multipart_create_refuses_redirect_without_following_location() {
    const REDIRECT: &str = concat!(
        "HTTP/1.1 307 Temporary Redirect\r\nLocation: /private-location?secret\r\n",
        "Content-Length: 0\r\nConnection: close\r\n\r\n"
    );
    let (storage, requests) = replies(&[REDIRECT]).await;
    let path = storage.path("fixture-object").unwrap();
    let error = storage.create(&path).await.unwrap_err();
    assert_eq!(
        error,
        Error::ObjectStep {
            step: "create",
            reason: "HTTP response",
            status: Some(307),
            retries: 0
        }
    );
    assert!(!format!("{error:?} {error}").contains("private-location"));
    assert_eq!(requests.await.unwrap().len(), 1);
}
