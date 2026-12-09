use super::*;
use crate::commands::Server;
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
}

pub(in crate::commands::mcp) async fn fake_server(
    responses: Vec<(&'static str, Value)>,
) -> (Session, tokio::task::JoinHandle<Vec<Request>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let session = Session {
        server: Server {
            origin: reqwest::Url::parse(&origin).unwrap(),
            client: reqwest::Client::builder().no_proxy().build().unwrap(),
        },
        access: HeaderValue::from_static("Bearer fixture"),
    };
    let handle = tokio::spawn(async move {
        let mut requests = Vec::new();
        for (status, response) in responses {
            let (socket, _) = timeout(Duration::from_secs(5), listener.accept())
                .await
                .expect("fixture request timed out")
                .unwrap();
            let mut stream = BufReader::new(socket);
            requests.push(read_request(&mut stream).await);
            let body = response.to_string();
            let wire = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.get_mut().write_all(wire.as_bytes()).await.unwrap();
        }
        requests
    });
    (session, handle)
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
    }
}
