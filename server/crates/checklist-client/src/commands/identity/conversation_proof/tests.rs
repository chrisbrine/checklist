use super::*;
use crate::transport::Trust;
use checklist_domain::identity::Digest;
use std::cell::Cell;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
    time::timeout,
};

#[tokio::test]
async fn conversation_proof_local_issue_waits_for_live_binding() {
    let (machine, challenge, listener) = loopback_fixture().await;
    let (binding, target) = proof_binding();
    let verified = Cell::new(false);
    let send = machine.issue_conversation_proof(&binding, target, async || {
        verified.set(true);
        Ok(())
    });
    let receive = async {
        let (socket, _) = listener.accept().await.unwrap();
        assert!(
            verified.get(),
            "POST reached the issuer before verification"
        );
        let mut stream = BufReader::new(socket);
        let mut line = String::new();
        stream.read_line(&mut line).await.unwrap();
        assert_eq!(line, "POST /v1/auth/agents/challenge HTTP/1.1\r\n");
        let body = json!({
            "envelope": challenge.envelope, "sealed_challenge": challenge.sealed_challenge
        });
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.to_string().len(),
        );
        stream.write_all(response.as_bytes()).await.unwrap();
    };
    let (result, ()) = timeout(Duration::from_secs(2), async {
        tokio::join!(send, receive)
    })
    .await
    .unwrap();
    assert!(result.is_ok());
}

#[tokio::test]
async fn conversation_proof_local_issue_refuses_lost_binding_without_posting() {
    let (machine, _, listener) = loopback_fixture().await;
    let (binding, target) = proof_binding();
    let send = machine.issue_conversation_proof(&binding, target, async || {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "fixture grant lost",
        ))
    });
    let result = timeout(Duration::from_secs(2), send).await;
    assert!(
        timeout(Duration::from_millis(150), listener.accept())
            .await
            .is_err(),
        "issuer observed a connection"
    );
    assert!(matches!(result, Ok(Err(error)) if error.kind() == io::ErrorKind::PermissionDenied));
}

#[tokio::test]
async fn conversation_proof_local_issue_stops_when_shim_closes_during_check() {
    use crate::commands::mcp::channel::serve_pending_proof;
    use tokio::{io::duplex, sync::Notify};

    let (machine, _, listener) = loopback_fixture().await;
    let (binding, target) = proof_binding();
    let (shim, broker) = duplex(256);
    let mut reader = BufReader::new(broker);
    let mut writer = tokio::io::sink();
    let checking = Notify::new();
    let issue = serve_pending_proof(
        &machine,
        &binding,
        target,
        (&mut reader, &mut writer),
        async |_| panic!("closed shim cannot receive proof"),
        async || {
            checking.notify_one();
            std::future::pending().await
        },
    );
    let close = async {
        checking.notified().await;
        drop(shim);
    };
    let (result, ()) = timeout(Duration::from_secs(2), async { tokio::join!(issue, close) })
        .await
        .expect("shim loss must interrupt the pending check");
    assert!(matches!(result, Err(error) if error.kind() == io::ErrorKind::PermissionDenied));
    assert!(
        timeout(Duration::from_millis(150), listener.accept())
            .await
            .is_err()
    );
}

async fn loopback_fixture() -> (Machine, SealedChallenge, TcpListener) {
    let (mut machine, mut challenge) = fixture();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    machine.server = Server {
        origin: reqwest::Url::parse(&origin).unwrap(),
        client: reqwest::Client::builder().no_proxy().build().unwrap(),
    };
    challenge.envelope.origin = origin;
    (machine, challenge, listener)
}

fn proof_binding() -> (BrokerBinding, ConversationProofTarget) {
    let worker_generation = uuid::Builder::from_custom_bytes([1; 16]).into_uuid();
    let binding = BrokerBinding {
        provider: "claude".into(),
        native_installation: "fixture-installation".into(),
        conversation: worker_generation.to_string(),
        subagent: None,
        parent_session: None,
        workspace_id: "fixture-workspace".into(),
        root_ref: "fixture-root".into(),
        root_fingerprint: Digest::hash(b"fixture root"),
        binding_scope: "claude_desktop".into(),
        roles: ["worker".into()].into(),
        capabilities: Default::default(),
    };
    let target = ConversationProofTarget {
        worker_generation,
        channel_pin: Digest::hash(b"fixture endpoint"),
        native_target: Digest::hash(b"fixture target"),
        delivery_attempt: Uuid::new_v4(),
        reported_uuid: None,
        signed_location: None,
    };
    (binding, target)
}

#[test]
fn sealed_proof_is_pinned_to_origin_installation_and_machine() {
    let (machine, challenge) = fixture();
    assert!(machine.check_sealed_challenge(&challenge).is_ok());
    let original = serde_json::to_value(&challenge.envelope).unwrap();
    for (field, value) in [
        ("origin", json!("https://other.test")),
        ("server_id", json!(Uuid::new_v4())),
        ("incarnation", json!(Uuid::new_v4())),
        ("issuer_id", json!("other-machine")),
        ("issuer_generation", json!("2")),
        ("command_id", json!(Uuid::new_v4())),
        ("challenge_nonce", json!(encode_secret(&[1; 32]))),
    ] {
        let mut changed = original.clone();
        changed[field] = value;
        let wrong = SealedChallenge {
            envelope: serde_json::from_value(changed).unwrap(),
            sealed_challenge: challenge.sealed_challenge.clone(),
        };
        assert!(machine.check_sealed_challenge(&wrong).is_err(), "{field}");
    }
}

#[test]
fn proof_reply_parser_rejects_duplicate_fields_and_alternate_tools() {
    let valid = br#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"checklist_conversation_proof","arguments":{"sealed_challenge":"fixture"}}}"#;
    assert!(validate_conversation_proof_reply(valid).is_ok());
    let text = std::str::from_utf8(valid).unwrap();
    for invalid in [
        text.replace("\"id\":1", "\"id\":2,\"id\":1"),
        text.replace("\"id\":1", "\"id\":null"),
        text.replace("checklist_conversation_proof", "message_ack"),
        text.replace(
            "\"sealed_challenge\"",
            "\"peer\":\"sibling\",\"sealed_challenge\"",
        ),
    ] {
        assert!(validate_conversation_proof_reply(invalid.as_bytes()).is_err());
    }
}

#[tokio::test]
async fn conversation_proof_local_copied_or_expired_return_cannot_reach_enrollment() {
    let (machine, wire) = fixture();
    let (binding, target) = proof_binding();
    let original = wire.sealed_challenge.clone();
    let pending = PendingConversationProof {
        wire,
        binding,
        target,
        key: [7; 32],
        deadline: Instant::now(),
    };
    let reply = |sealed: &str| {
        serde_json::to_vec(&json!({
            "jsonrpc":"2.0","id":1,"method":"tools/call","params":{
                "name":CONVERSATION_PROOF_TOOL,"arguments":{"sealed_challenge":sealed}
            }
        }))
        .unwrap()
    };
    assert!(pending.reply_id(&reply(&encode_secret(&[9; 60]))).is_err());
    let result = machine
        .finish_conversation_proof(pending, &reply(&original), async || {
            panic!("expired proof reached enrollment")
        })
        .await;
    assert!(matches!(result, Err(error) if error.kind() == io::ErrorKind::TimedOut));
}

fn fixture() -> (Machine, SealedChallenge) {
    let installation = Installation {
        server_id: Uuid::new_v4(),
        incarnation: Uuid::new_v4(),
    };
    let origin = "https://proof.test";
    let secret = encode_secret(&[7; 32]);
    let access_id = Uuid::new_v4();
    let refresh_id = Uuid::new_v4();
    let credentials = json!({
        "issuer_id":"fixture-machine", "issuer_generation":"1", "audience":"machine",
        "access_token":format!("machine.access.{access_id}.{secret}"),
        "refresh_token":format!("machine.refresh.{refresh_id}.{secret}"), "expires_in":60
    });
    let key = Attestor::generate_key().unwrap();
    let machine = Machine::resume(
        Server::new(origin, Trust::Platform).unwrap(),
        origin,
        installation,
        Attestor::from_pkcs8(&key).unwrap(),
        credentials,
    )
    .unwrap();
    let envelope = Envelope {
        v: 1,
        purpose: "agent_enroll".into(),
        method: "POST /v1/auth/agents/enroll".into(),
        server_id: installation.server_id,
        incarnation: installation.incarnation,
        origin: origin.into(),
        issuer_id: "fixture-machine".into(),
        issuer_generation: "1".into(),
        challenge_id: Uuid::new_v4(),
        challenge_nonce: String::new(),
        expires_at: "2026-12-04T03:00:00Z".into(),
        project_id: None,
        command_id: Uuid::nil(),
        payload_sha256: Digest::hash(b"fixture"),
    };
    (
        machine,
        SealedChallenge {
            envelope,
            sealed_challenge: encode_secret(&[2; 60]),
        },
    )
}

// An exclusive channel is the binding. Claude Code adds `_meta` with
// `claudecode/toolUseId` to each tools/call; it names no thread. A thread
// claim on that channel stays refused.
#[test]
fn conversation_proof_local_claude_reply_accepts_host_metadata_without_a_thread() {
    let (_, wire) = fixture();
    let (binding, target) = proof_binding();
    let sealed = wire.sealed_challenge.clone();
    let pending = PendingConversationProof {
        wire,
        key: [7; 32],
        binding,
        target,
        deadline: Instant::now() + Duration::from_secs(60),
    };
    let mut call = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
        "name":CONVERSATION_PROOF_TOOL,"arguments":{"sealed_challenge":sealed}
    }});
    let matches = |call: &Value| pending.reply_id(&serde_json::to_vec(call).unwrap()).is_ok();
    assert!(matches(&call));
    call["params"]["_meta"]["claudecode/toolUseId"] = json!("toolu_fixture");
    assert!(matches(&call));
    call["params"]["_meta"]["threadId"] = json!(Uuid::new_v4());
    assert!(!matches(&call));
}

#[test]
fn conversation_proof_local_codex_reply_matches_only_the_host_thread() {
    let (_, wire) = fixture();
    let (mut binding, target) = proof_binding();
    let thread = Uuid::new_v4();
    binding.provider = "codex".into();
    binding.binding_scope = "codex_desktop".into();
    binding.conversation = thread.to_string();
    let sealed = wire.sealed_challenge.clone();
    let pending = PendingConversationProof {
        wire,
        key: [7; 32],
        binding,
        target,
        deadline: Instant::now() + Duration::from_secs(60),
    };
    let mut call = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
        "name":CONVERSATION_PROOF_TOOL,"arguments":{"sealed_challenge":sealed}
    }});
    let matches = |call: &Value| pending.reply_id(&serde_json::to_vec(call).unwrap()).is_ok();
    assert!(!matches(&call));
    call["params"]["_meta"]["threadId"] = json!(Uuid::new_v4());
    assert!(!matches(&call));
    call["params"]["_meta"]["threadId"] = json!(thread);
    assert!(matches(&call));
    call["params"]["arguments"]["sealed_challenge"] = json!(encode_secret(&[9; 60]));
    assert!(!matches(&call));
}
