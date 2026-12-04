use super::{Digest, File, StagedCapture};
use serde_json::json;
use std::{io::Seek, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
    time::timeout,
};

const FIXTURE: &[u8] = include_bytes!("archive.fixture");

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
    let staged = StagedCapture::from_file(file, details)
        .unwrap_or_else(|_| panic!("fixture did not match its staging metadata"));
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let (put, _) = staged.into_upload(client.put(url));
    let request = put.build().unwrap();
    let offset_before_send = offset_probe.stream_position().unwrap();
    let streamed = request.body().is_some_and(|body| body.as_bytes().is_none());

    let (response, ()) = timeout(Duration::from_secs(5), async {
        tokio::join!(client.execute(request), receive_upload(listener))
    })
    .await
    .expect("loopback upload timed out");

    assert_eq!(response.unwrap().status(), reqwest::StatusCode::NO_CONTENT);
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
