//! Integration tests for `checklist/integration_stdin` broker staging & zeroization (`CL-751`).

use checklist_client::commands::{
    BrokerBinding, INTEGRATION_STDIN_METHOD, Machine, ParsedIntegrationStdin,
    channel_verification_error, execute_integration_stdin,
    mcp::{
        Mcp,
        channel::{ChannelOptions, serve_with_workspace_and_source},
    },
};
use serde_json::{Value, json};
use std::io;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use uuid::Uuid;

const SECRET: &str = "ghp_brokerSecretToken0123456789abcdefgh";
const HANDLE: &str = "ih_opaque_handle_9876543210";

struct RecordedReq {
    path: String,
    body: Value,
}

async fn scripted_http(
    replies: Vec<(&'static str, Value)>,
) -> (
    checklist_client::commands::Session,
    Arc<Mutex<Vec<RecordedReq>>>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let rec_task = Arc::clone(&recorded);
    tokio::spawn(async move {
        for (status, body) in replies {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 8192];
            let n = sock.read(&mut buf).await.unwrap();
            let text = String::from_utf8_lossy(&buf[..n]);
            let first = text.lines().next().unwrap_or("");
            let path = first.split_whitespace().nth(1).unwrap_or("").to_owned();
            let body_json = text
                .split_once("\r\n\r\n")
                .and_then(|(_, b)| serde_json::from_str::<Value>(b.trim()).ok())
                .unwrap_or(Value::Null);
            rec_task.lock().unwrap().push(RecordedReq {
                path,
                body: body_json,
            });
            let resp_bytes = serde_json::to_vec(&body).unwrap();
            let head = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                resp_bytes.len()
            );
            sock.write_all(head.as_bytes()).await.unwrap();
            sock.write_all(&resp_bytes).await.unwrap();
        }
    });
    let origin = format!("http://{addr}");
    let url = reqwest::Url::parse(&origin).unwrap();
    let server = checklist_client::commands::Server::loopback_fixture(url).unwrap();
    let tok = format!(
        "agent.access.{}.{}",
        Uuid::new_v4(),
        checklist_client::commands::encode_secret(&[3u8; 32])
    );
    let session = server.session(&origin, &tok).unwrap();
    (session, recorded)
}

#[tokio::test]
async fn execute_integration_stdin_stages_connects_edits_and_never_leaks_secret() {
    let (session, recorded) = scripted_http(scripted_replies()).await;
    let _mcp = Mcp::new(session.clone());
    let _binding: BrokerBinding = serde_json::from_value(json!({
        "provider": "claude",
        "native_installation": "fixture",
        "conversation": "conv",
        "workspace_id": "ws",
        "root_ref": "root",
        "root_fingerprint": "ab".repeat(32),
        "binding_scope": "claude_container",
        "roles": ["worker"],
        "capabilities": ["integration_connect", "integration_connection_edit"],
    }))
    .unwrap();
    assert_connect_and_edit_never_leak_secret(&session).await;
    assert_recorded_staging_requests(&recorded.lock().unwrap());
}

fn scripted_replies() -> Vec<(&'static str, Value)> {
    let (cmd1, cmd2) = (Uuid::new_v4(), Uuid::new_v4());
    vec![
        ("200 OK", json!({"data": {"credential_handle": HANDLE}})),
        (
            "200 OK",
            json!({"command_id": cmd1, "command_admission": "proof-1"}),
        ),
        (
            "200 OK",
            json!({"command_id": cmd1, "command_outcome": "succeeded", "data": {"connection": {"id": "conn-1", "provider_id": "gitea", "revision": 1}}}),
        ),
        ("200 OK", json!({"data": {"credential_handle": HANDLE}})),
        (
            "200 OK",
            json!({"command_id": cmd2, "command_admission": "proof-2"}),
        ),
        (
            "200 OK",
            json!({"command_id": cmd2, "command_outcome": "succeeded", "data": {"connection": {"id": "conn-1", "revision": 2}}}),
        ),
        (
            "403 Forbidden",
            json!({"error": {"code": "INTEGRATION_OWNER_OR_ORCHESTRATOR_REQUIRED", "details": {}}}),
        ),
    ]
}

async fn assert_connect_and_edit_never_leak_secret(session: &checklist_client::commands::Session) {
    let mut ok_verify = async || Ok(());
    let conn_reply = execute_integration_stdin(
        session,
        json!({
            "jsonrpc": "2.0", "id": 1, "method": INTEGRATION_STDIN_METHOD,
            "params": {"action": "connect", "provider_id": "gitea", "host": "git.nalgrove.home.arpa", "account_display": "checklist-bot", "secret_payload": SECRET}
        }),
        &mut ok_verify,
    )
    .await;
    assert_eq!(conn_reply["result"]["command_outcome"], "succeeded");
    assert!(!conn_reply.to_string().contains(SECRET));

    let edit_reply = execute_integration_stdin(
        session,
        json!({
            "jsonrpc": "2.0", "id": 2, "method": INTEGRATION_STDIN_METHOD,
            "params": {"action": "edit", "connection_id": "conn-1", "provider_id": "gitea", "expected_revision": 1, "secret_payload": SECRET}
        }),
        &mut ok_verify,
    )
    .await;
    assert_eq!(edit_reply["result"]["data"]["connection"]["revision"], 2);
    assert!(!edit_reply.to_string().contains(SECRET));

    let refused = execute_integration_stdin(
        session,
        json!({
            "jsonrpc": "2.0", "id": 3, "method": INTEGRATION_STDIN_METHOD,
            "params": {"action": "connect", "provider_id": "gitea", "secret_payload": SECRET}
        }),
        &mut ok_verify,
    )
    .await;
    assert_eq!(
        refused["result"]["error"]["code"],
        "INTEGRATION_OWNER_OR_ORCHESTRATOR_REQUIRED"
    );
    assert!(!refused.to_string().contains(SECRET));
}

fn assert_recorded_staging_requests(reqs: &[RecordedReq]) {
    assert_eq!(reqs.len(), 7);
    assert_eq!(reqs[0].path, "/v1/integrations/credentials/stage");
    assert_eq!(reqs[0].body["secret_payload"], SECRET);
    assert_eq!(reqs[2].path, "/v1/commands/integration_connect");
    assert_eq!(reqs[2].body["credential_handle"], HANDLE);
    assert!(!reqs[2].body.to_string().contains(SECRET));
    assert_eq!(reqs[5].path, "/v1/commands/integration_connection_edit");
    assert_eq!(reqs[5].body["credential_handle"], HANDLE);
    assert!(!reqs[5].body.to_string().contains(SECRET));
}

#[tokio::test]
async fn integration_stdin_parses_before_verify_and_blocks_stage_on_first_failure() {
    let (session, recorded) = scripted_http(vec![]).await;

    let calls = AtomicUsize::new(0);
    let mut counting_verify = async || {
        calls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    };
    let invalid = execute_integration_stdin(
        &session,
        json!({"jsonrpc": "2.0", "id": 10, "method": INTEGRATION_STDIN_METHOD, "params": {"action": "connect", "provider_id": "gitea"}}),
        &mut counting_verify,
    )
    .await;
    assert_eq!(invalid["error"]["code"], -32602);
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    let fail_calls = AtomicUsize::new(0);
    let mut fail_first = async || {
        fail_calls.fetch_add(1, Ordering::SeqCst);
        Err(io::Error::other("first verify failed"))
    };
    let first_failed =
        execute_integration_stdin(&session, connect_request(11), &mut fail_first).await;
    assert_eq!(
        first_failed["result"]["error"]["code"],
        "CHANNEL_VERIFICATION_FAILED"
    );
    assert_eq!(fail_calls.load(Ordering::SeqCst), 1);
    assert!(!first_failed.to_string().contains(SECRET));
    assert!(recorded.lock().unwrap().is_empty());
}

#[tokio::test]
async fn integration_stdin_rechecks_between_stage_and_submit() {
    let (session, recorded) = scripted_http(vec![(
        "200 OK",
        json!({"data": {"credential_handle": HANDLE}}),
    )])
    .await;

    let calls = AtomicUsize::new(0);
    let mut fail_second = async || verify_once(&calls);
    let second_failed =
        execute_integration_stdin(&session, connect_request(12), &mut fail_second).await;
    assert_eq!(
        second_failed["result"]["error"]["code"],
        "CHANNEL_VERIFICATION_FAILED"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert!(!second_failed.to_string().contains(SECRET));
    let reqs = recorded.lock().unwrap();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].path, "/v1/integrations/credentials/stage");

    let parsed = ParsedIntegrationStdin::parse(connect_request(13)).unwrap();
    let err_reply = channel_verification_error(parsed.into_id(), "revoked");
    assert_eq!(err_reply["id"], 13);
    assert_eq!(
        err_reply["result"]["error"]["code"],
        "CHANNEL_VERIFICATION_FAILED"
    );
}

fn verify_once(calls: &AtomicUsize) -> io::Result<()> {
    if calls.fetch_add(1, Ordering::SeqCst) == 0 {
        return Ok(());
    }
    Err(io::Error::other("second verify failed"))
}

fn connect_request(id: i64) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": INTEGRATION_STDIN_METHOD,
        "params": {"action": "connect", "provider_id": "gitea", "secret_payload": SECRET}
    })
}

#[test]
fn serve_with_workspace_and_source_is_send_for_tokio_spawn() {
    fn assert_spawnable(
        mut machine: Machine,
        binding: BrokerBinding,
    ) -> tokio::task::JoinHandle<io::Result<()>> {
        let (_client, host) = tokio::io::duplex(1024);
        let (host_read, mut host_write) = tokio::io::split(host);
        tokio::spawn(async move {
            serve_with_workspace_and_source(
                &mut machine,
                &binding,
                &mut tokio::io::BufReader::new(host_read),
                &mut host_write,
                async |_| Ok(None),
                ChannelOptions {
                    verified_workspace: Some("send-proof-workspace"),
                    source: None,
                },
            )
            .await
        })
    }
    let _ =
        assert_spawnable as fn(Machine, BrokerBinding) -> tokio::task::JoinHandle<io::Result<()>>;
}
