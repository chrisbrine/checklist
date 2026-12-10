use super::*;
use crate::commands::{Digest, Server};
use reqwest::header::HeaderValue;
use std::time::Duration;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
    time::timeout,
};

pub(in crate::commands::mcp) const PROOF: &str = "fixture-admission";

pub(in crate::commands::mcp) fn in_flight(command: Uuid) -> Value {
    json!({
        "command_id":command,"command_outcome":"unknown",
        "error":{"code":"OBJECT_TRANSFER_IN_FLIGHT"}
    })
}

#[tokio::test]
async fn attachment_publication_retries_with_the_same_admitted_write() {
    let command = Uuid::new_v4();
    let refused = json!({"jsonrpc":"2.0","id":1,
        "result":{"isError":true,"structuredContent":in_flight(command)}});
    let published = json!({"jsonrpc":"2.0","id":1,"result":{"structuredContent":{
        "command_id":command,"command_outcome":"succeeded"
    }}});
    let (session, requests) = fake_server(vec![
        ("409 Conflict", refused.clone()),
        ("409 Conflict", refused),
        ("200 OK", published.clone()),
    ])
    .await;
    let mut mcp = Mcp::new(session);
    let mut verify = async |_| Ok(None);
    let mut binding = channel::LiveBinding::new(None, &mut verify);
    let params = json!({"name":"attachment_add","arguments":{
        "staged_upload":Uuid::new_v4(),"command_id":command
    },"_meta":{COMMAND_ADMISSION:PROOF}});
    let deadline = Instant::now() + Duration::from_secs(5);
    let reply = mcp
        .finish_write(
            &json!(1),
            &params,
            command,
            (Some(deadline), false),
            &mut binding,
        )
        .await
        .unwrap();
    assert_eq!(reply, published);
    for request in requests.await.unwrap() {
        assert_eq!(request.path, "/mcp");
        assert_eq!(request.body["params"]["arguments"], params["arguments"]);
        assert_eq!(request.body["params"]["_meta"][COMMAND_ADMISSION], PROOF);
    }
}

pub(in crate::commands::mcp) struct Request {
    pub path: String,
    pub headers: String,
    pub body: Value,
    pub digest: Digest,
}

pub(in crate::commands::mcp) async fn fake_server(
    responses: Vec<(&'static str, Value)>,
) -> (Session, tokio::task::JoinHandle<Vec<Request>>) {
    scripted_server(
        responses
            .into_iter()
            .map(|(status, body)| Reply::Json(status, body))
            .collect(),
    )
    .await
}

type CheckedReply = Box<dyn FnOnce(&Request) -> (&'static str, Value) + Send>;

pub(in crate::commands::mcp) enum Reply {
    Json(&'static str, Value),
    Check(CheckedReply),
    Hold,
    HoldAfter(tokio::sync::oneshot::Sender<()>),
    Drop,
    CapturePut(tokio::sync::oneshot::Receiver<()>, bool),
    Range(u64, u64, Vec<u8>),
    Whole(Vec<u8>),
}

pub(in crate::commands::mcp) async fn scripted_server(
    responses: Vec<Reply>,
) -> (Session, tokio::task::JoinHandle<Vec<Request>>) {
    scripted_server_with(|_| responses).await
}

pub(in crate::commands::mcp) async fn scripted_server_with(
    responses: impl FnOnce(&str) -> Vec<Reply>,
) -> (Session, tokio::task::JoinHandle<Vec<Request>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let responses = responses(&origin);
    let session = Session {
        server: Server::with_clients(
            reqwest::Url::parse(&origin).unwrap(),
            crate::transport::Trust::Platform,
            false,
        )
        .unwrap(),
        access: HeaderValue::from_static("Bearer fixture"),
    };
    let handle = tokio::spawn(async move {
        let mut requests = Vec::new();
        let mut held = Vec::new();
        let mut puts = Vec::new();
        for response in responses {
            let (socket, _) = timeout(Duration::from_secs(5), listener.accept())
                .await
                .expect("fixture request timed out")
                .unwrap();
            let mut stream = BufReader::new(socket);
            let request = read_request(&mut stream).await;
            handle_reply(response, stream, &request, &mut held, &mut puts).await;
            requests.push(request);
        }
        for put in puts {
            put.await.unwrap();
        }
        requests
    });
    (session, handle)
}

async fn handle_reply(
    response: Reply,
    mut stream: BufReader<tokio::net::TcpStream>,
    request: &Request,
    held: &mut Vec<BufReader<tokio::net::TcpStream>>,
    puts: &mut Vec<tokio::task::JoinHandle<()>>,
) {
    match response {
        Reply::Hold => held.push(stream),
        Reply::HoldAfter(stored) => {
            stored.send(()).unwrap();
            held.push(stream);
        }
        Reply::Drop => (),
        Reply::CapturePut(gate, ok) => {
            puts.push(tokio::spawn(capture_put(stream.into_inner(), gate, ok)));
        }
        Reply::Json(status, body) => write_reply(stream.get_mut(), (status, body)).await,
        Reply::Check(check) => write_reply(stream.get_mut(), check(request)).await,
        Reply::Range(offset, size, bytes) => {
            assert!(!request.headers.contains("authorization:"));
            let end = offset + bytes.len() as u64 - 1;
            assert!(
                request
                    .headers
                    .contains(&format!("range: bytes={offset}-{end}\r\n"))
            );
            assert!(request.headers.contains("x-checklist-grant:"));
            let head = format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {offset}-{end}/{size}\r\nConnection: close\r\n\r\n",
                bytes.len()
            );
            stream.get_mut().write_all(head.as_bytes()).await.unwrap();
            stream.get_mut().write_all(&bytes).await.unwrap();
        }
        Reply::Whole(bytes) => {
            assert!(request.headers.contains("x-checklist-grant:"));
            assert!(!request.headers.contains("range:"));
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                bytes.len()
            );
            stream.get_mut().write_all(head.as_bytes()).await.unwrap();
            stream.get_mut().write_all(&bytes).await.unwrap();
        }
    }
}

async fn capture_put(
    mut socket: tokio::net::TcpStream,
    release: tokio::sync::oneshot::Receiver<()>,
    respond: bool,
) {
    release.await.unwrap();
    if respond {
        write_reply(&mut socket, ("200 OK", json!({}))).await;
    }
}

async fn write_reply(socket: &mut tokio::net::TcpStream, (status, body): (&str, Value)) {
    let body = body.to_string();
    let wire = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    socket.write_all(wire.as_bytes()).await.unwrap();
}

async fn read_request(stream: &mut BufReader<tokio::net::TcpStream>) -> Request {
    let mut head = String::new();
    loop {
        let start = head.len();
        assert_ne!(stream.read_line(&mut head).await.unwrap(), 0);
        if &head[start..] == "\r\n" {
            break;
        }
    }
    let path = head.split_ascii_whitespace().nth(1).unwrap().to_owned();
    let headers = head.to_ascii_lowercase();
    let length = headers
        .lines()
        .find_map(|line| line.strip_prefix("content-length: "))
        .map_or(0, |length| length.parse().unwrap());
    let mut bytes = vec![0; length];
    stream.read_exact(&mut bytes).await.unwrap();
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    Request {
        path,
        headers,
        body,
        digest: Digest::hash(&bytes),
    }
}
