use super::*;
use tokio::io::{AsyncWriteExt, BufReader};

#[tokio::test]
async fn cancelled_source_dispatch_allows_started_renewal_to_settle() {
    let (mut peer, broker) = tokio::io::duplex(1024);
    let (reader, mut writer) = tokio::io::split(broker);
    let mut reader = BufReader::new(reader);
    let mut io = BrokerIo::new(&mut reader, &mut writer);
    let (issued, started) = oneshot::channel();
    let (settle, response) = oneshot::channel();
    let renewal = async {
        issued.send(()).unwrap();
        response.await.unwrap();
        Ok(())
    };
    let drive = async {
        started.await.unwrap();
        write_frame(&mut peer, &cancel_request(&json!(1)))
            .await
            .unwrap();
        settle.send(()).unwrap();
    };
    let deadline = Instant::now() + Duration::from_secs(2);
    let id = json!(1);
    let (result, ()) = tokio::join!(io.before_renewal(&id, deadline, renewal), drive);
    assert!(matches!(result.unwrap(), BeforeDispatch::Cancelled));
}

#[tokio::test]
async fn terminal_refresh_closes_idle_live_binding_without_waiting_for_stdin() {
    let (_sender, receiver) = tokio::io::duplex(1024);
    let mut reader = BufReader::new(receiver);
    let mut buffer = Vec::new();
    let frame = timeout(
        Duration::from_millis(100),
        refresh_frame(read_frame_into(&mut reader, FRAME_BYTES, &mut buffer)),
    )
    .await
    .expect("idle live channel must close immediately")
    .unwrap();
    assert!(frame.is_none());
}

#[tokio::test]
async fn terminal_refresh_closes_live_binding_with_an_incomplete_frame() {
    let (mut sender, receiver) = tokio::io::duplex(1024);
    sender.write_all(b"{\"id\":1").await.unwrap();
    let mut reader = BufReader::new(receiver);
    let mut buffer = Vec::new();
    assert!(
        refresh_frame(read_frame_into(&mut reader, FRAME_BYTES, &mut buffer))
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(buffer, b"{\"id\":1");
}

#[tokio::test]
async fn terminal_refresh_preserves_queued_read_write_and_replay_replies() {
    let command = Uuid::new_v4();
    let requests = [
        json!({"id":1,"method":"tools/list"}),
        json!({"id":2,"method":"tools/call","params":{"name":"message_send"}}),
        json!({"id":3,"method":"tools/call","params":{
            "name":"message_send","arguments":{"command_id":command}
        }}),
    ];
    for (index, request) in requests.into_iter().enumerate() {
        let (mut sender, receiver) = tokio::io::duplex(4096);
        sender
            .write_all(format!("{request}\n").as_bytes())
            .await
            .unwrap();
        let mut reader = BufReader::new(receiver);
        let mut buffer = Vec::new();
        let frame = refresh_frame(read_frame_into(&mut reader, FRAME_BYTES, &mut buffer))
            .await
            .unwrap()
            .unwrap();
        let reply = refresh_failure(&decode_frame(&frame).unwrap());
        assert_eq!(reply["id"], request["id"]);
        let data = &reply["result"]["structuredContent"];
        match index {
            0 => assert_eq!(reply["error"]["code"], -32000),
            1 => assert_eq!(data["error"]["code"], "SESSION_REFRESH_FAILED"),
            _ => assert_eq!(
                (&data["error"]["code"], &data["command_id"]),
                (&json!("COMMAND_OUTCOME_UNKNOWN"), &json!(command))
            ),
        }
    }
}

#[tokio::test]
async fn terminal_refresh_keeps_eof_and_read_errors() {
    let (sender, receiver) = tokio::io::duplex(1024);
    drop(sender);
    let mut reader = BufReader::new(receiver);
    let mut buffer = Vec::new();
    assert!(
        refresh_frame(read_frame_into(&mut reader, FRAME_BYTES, &mut buffer))
            .await
            .unwrap()
            .is_none()
    );
    let mut reader = std::io::Cursor::new(b"too long\n");
    let error = refresh_frame(read_frame_into(&mut reader, 3, &mut buffer))
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), "Checklist JSON frame exceeds the limit");
}

struct SlowStager;
impl SourceCapture for SlowStager {
    fn prove_file_scopes(
        &self,
        _: FileScopeCommand<'_>,
        _: &[RequestedFile],
    ) -> io::Result<SignedFileScopes> {
        std::thread::sleep(Duration::from_millis(450));
        Err(io::Error::other("FILE_SCOPE_TIMEOUT"))
    }
}

async fn slow_claim_fixture() -> (Mcp, tokio::task::JoinHandle<usize>, BrokerBinding) {
    use crate::commands::mcp::tests::upload_retry::{PROOF, fake_server};

    let command = Uuid::new_v4();
    let (session, requests) = fake_server(vec![
        (
            "200 OK",
            json!({"jsonrpc":"2.0","id":"checklist-catalog","result":{
                "_meta":{"checklist/workspace-project":"primary"},
                "tools":[{"name":"work_claim","annotations":{"readOnlyHint":false},"inputSchema":{"properties":{}}}]
            }}),
        ),
        (
            "200 OK",
            json!({"command_id":command,"command_admission":PROOF,
                "file_scope_binding":{"session_id":"session","session_generation":1,
                    "workspace_id":"workspace","workspace_revision":1,
                    "root_fingerprint":checklist_domain::identity::Digest::hash(b"root")}}),
        ),
    ])
    .await;
    let binding: BrokerBinding = serde_json::from_value(json!({
        "provider":"codex","native_installation":"fixture-machine","conversation":"fixture-conv",
        "workspace_id":"workspace","root_ref":"fixture-root","root_fingerprint":"ab".repeat(32),
        "binding_scope":"codex_container","roles":["worker"],"capabilities":["work_claim"],
    }))
    .unwrap();
    let count = tokio::spawn(async move { requests.await.unwrap().len() });
    (Mcp::new(session), count, binding)
}

#[tokio::test]
async fn slow_file_scope_verification_beats_broker_deadline_with_diagnostic() {
    let (mut mcp, requests, binding) = slow_claim_fixture().await;
    let (_peer, broker) = tokio::io::duplex(4096);
    let (reader, mut writer) = tokio::io::split(broker);
    let mut reader = BufReader::new(reader);
    let mut io = BrokerIo::new(&mut reader, &mut writer);
    let source: Arc<dyn SourceCapture> = Arc::new(SlowStager);
    let mut verify = async |_| Ok(None);
    let request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
        "name":"work_claim",
        "arguments":{"project_id":"primary","task_id":"ticket","expected_revision":1,
            "file_scopes":[{"path":"src/lib.rs","access":"write"}]}
    }});
    let window = RequestWindow {
        id: json!(1),
        replay: None,
        deadline: Instant::now() + Duration::from_millis(240),
    };
    let (reply, disposition) = io
        .exchange(
            &mut mcp,
            &binding,
            (Some(&source), &mut verify),
            request,
            window,
        )
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(disposition, Disposition::Continue));
    assert!(
        reply.get("error").is_none(),
        "broker timeout masked diagnostic: {reply}"
    );
    let error = &reply["result"]["structuredContent"]["error"];
    assert_eq!(error["code"], "FILE_ACCESS_REQUIRED", "{reply}");
    assert_eq!(
        error["details"]["reason"], "verification_timed_out",
        "{reply}"
    );
    assert!(error["details"]["next_step"].is_string(), "{reply}");
    assert_eq!(requests.await.unwrap(), 2);
}
