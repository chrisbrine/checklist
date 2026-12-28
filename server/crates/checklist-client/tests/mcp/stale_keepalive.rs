//! CL-708: the server closes a pooled keep-alive connection between two MCP
//! calls. The second call, a write, still succeeds without an agent-visible
//! error, and its replay reuses the same admission and applies exactly once.

use checklist_client::commands::{Server, Session, mcp::Mcp};
use checklist_client_transport::{command::COMMAND_ADMISSION, mcp::intent::COMMAND_ID};
use reqwest::header::HeaderValue;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use uuid::Uuid;

/// One request as the fixture saw it.
#[derive(Clone, Debug, PartialEq)]
struct Seen {
    connection: usize,
    path: String,
    command: Option<String>,
    admission: Option<String>,
}

#[derive(Default)]
struct Ledger {
    seen: Vec<Seen>,
    /// Commands whose effect was applied; a replay returns the stored outcome.
    applied: HashSet<String>,
    /// Close the next request's connection without a reply.
    close_next: bool,
    /// Apply the next write, then close its connection without a reply.
    lose_next_reply: bool,
}

type Shared = Arc<Mutex<Ledger>>;

fn rpc(request: &Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": request["id"], "result": result})
}

fn tool(name: &str) -> Value {
    json!({"name": name, "annotations": {"readOnlyHint": false},
        "inputSchema": {"type": "object", "properties": {"command_id": {"type": "string"}}}})
}

/// The reply for one request, or `None` to close the connection without one.
fn answer(ledger: &mut Ledger, seen: Seen, body: &Value) -> Option<Value> {
    let command = seen.command.clone();
    ledger.seen.push(seen.clone());
    if std::mem::take(&mut ledger.close_next) {
        return None;
    }
    if seen.path == "/v1/command-admissions" {
        let proof = format!("fixture-admission-{}", ledger.seen.len());
        return Some(json!({"command_id": Uuid::new_v4(), "command_admission": proof}));
    }
    if body["method"] == "tools/list" {
        let tools = json!({"tools": [tool("task_create"), tool("task_edit")]});
        return Some(rpc(body, tools));
    }
    let command = command.expect("an admitted write carries its command ID");
    ledger.applied.insert(command.clone());
    let outcome = json!({"command_id": command, "command_outcome": "succeeded"});
    let reply = rpc(body, json!({"structuredContent": outcome}));
    (!std::mem::take(&mut ledger.lose_next_reply)).then_some(reply)
}

async fn serve(listener: TcpListener, ledger: Shared) {
    for connection in 1.. {
        let Ok((socket, _)) = listener.accept().await else {
            return;
        };
        tokio::spawn(keep_alive(socket, connection, ledger.clone()));
    }
}

async fn keep_alive(socket: TcpStream, connection: usize, ledger: Shared) {
    let mut stream = BufReader::new(socket);
    while let Some((path, body)) = read_request(&mut stream).await {
        let arguments = &body["params"]["arguments"];
        let meta = &body["params"]["_meta"];
        let field = |value: &Value| value.as_str().map(str::to_owned);
        let seen = Seen {
            connection,
            path,
            command: field(&arguments["command_id"]).or_else(|| field(&meta[COMMAND_ID])),
            admission: field(&meta[COMMAND_ADMISSION]),
        };
        let Some(reply) = answer(&mut ledger.lock().unwrap(), seen, &body) else {
            return;
        };
        let reply = reply.to_string();
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            reply.len()
        );
        let wire = head + &reply;
        stream.get_mut().write_all(wire.as_bytes()).await.unwrap();
    }
}

async fn read_request(stream: &mut BufReader<TcpStream>) -> Option<(String, Value)> {
    let mut head = String::new();
    while !head.ends_with("\r\n\r\n") {
        if stream.read_line(&mut head).await.ok()? == 0 {
            return None;
        }
    }
    let lower = head.to_ascii_lowercase();
    let length = lower
        .lines()
        .find_map(|line| line.strip_prefix("content-length: "))
        .map_or(0, |length| length.parse().unwrap());
    let mut bytes = vec![0; length];
    stream.read_exact(&mut bytes).await.ok()?;
    let path = head.split_ascii_whitespace().nth(1)?.to_owned();
    Some((path, serde_json::from_slice(&bytes).unwrap_or(Value::Null)))
}

async fn fixture() -> (Mcp, Shared) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = reqwest::Url::parse(&format!("http://{}", listener.local_addr().unwrap()));
    let ledger = Shared::default();
    tokio::spawn(serve(listener, ledger.clone()));
    let server = Server::loopback_fixture(origin.unwrap()).unwrap();
    let session = Session::fixture(server, HeaderValue::from_static("Bearer fixture"));
    (Mcp::new(session), ledger)
}

fn call(id: u64, name: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
        "params": {"name": name, "arguments": {"project_id": "p", "task_id": "CL-1"}}})
}

fn succeeded(reply: &Value) -> String {
    let result = &reply["result"];
    assert_ne!(result["isError"], true, "{reply}");
    assert_eq!(result["structuredContent"]["command_outcome"], "succeeded");
    result["structuredContent"]["command_id"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[tokio::test]
async fn a_write_after_the_server_closed_its_pooled_connection_applies_once() {
    let (mut mcp, ledger) = fixture().await;
    succeeded(&mcp.exchange(call(1, "task_create")).await);
    let (before, pooled) = {
        let ledger = ledger.lock().unwrap();
        (ledger.seen.len(), ledger.seen.last().unwrap().connection)
    };
    {
        // The server closes the pooled connection as the next request arrives,
        // then loses the reply of the write it applies.
        let mut ledger = ledger.lock().unwrap();
        ledger.close_next = true;
        ledger.lose_next_reply = true;
    }
    let edit = succeeded(&mcp.exchange(call(2, "task_edit")).await);

    let ledger = ledger.lock().unwrap();
    let second: Vec<&Seen> = ledger.seen.iter().skip(before).collect();
    let [closed, admitted, lost, replayed] = second.as_slice() else {
        panic!("unexpected requests: {second:?}");
    };
    // The stale admission request went out on the pooled connection, met its
    // close, and was sent again on a new connection.
    assert_eq!(
        (closed.connection, closed.path.as_str()),
        (pooled, "/v1/command-admissions")
    );
    assert_eq!(admitted.path, "/v1/command-admissions");
    assert_ne!(admitted.connection, pooled);
    // The write replay carries the same command ID and the same admission.
    assert_eq!(lost.path, "/mcp");
    assert_eq!(lost.command.as_deref(), Some(edit.as_str()));
    assert!(
        lost.admission
            .as_deref()
            .is_some_and(|proof| proof.starts_with("fixture-admission-"))
    );
    assert_eq!(
        (&replayed.command, &replayed.admission),
        (&lost.command, &lost.admission)
    );
    // Each call applied once; a replay under a new command ID would add one.
    assert!(ledger.applied.contains(&edit));
    assert_eq!(ledger.applied.len(), 2);
}
