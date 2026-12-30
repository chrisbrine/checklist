use crate::identity_fixture::native_binding;
use axum::{Json, Router, routing::post};
use axum_server::tls_rustls::RustlsConfig;
use checklist_client::{
    commands::{
        Attestor, Installation, Machine, Server, encode_secret,
        mcp::{channel, tool_error},
    },
    transport::Trust,
};
use checklist_domain::identity::{Digest, Envelope};
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair};
use ring::{
    rand::SystemRandom,
    signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair},
};
use serde_json::{Value, json};
use std::{io, net::TcpListener, sync::Arc, time::Duration};
use tokio::{
    io::{BufReader, duplex, split},
    time::{Instant, timeout},
};
use uuid::Uuid;

// No fixture is allowed to produce an archive or sign evidence. This request
// must fail validation in the same enrolled channel the Linux host enters.
struct NoSourceProduction;

impl channel::SourceCapture for NoSourceProduction {
    fn stage(&self, _: &[String], _: Instant) -> io::Result<(channel::StagedFile, Value)> {
        panic!("an invalid selection must not reach staging");
    }

    fn verify_launch(&self) -> io::Result<()> {
        panic!("an invalid selection must not authorize an upload");
    }

    fn sign(&self, _: &str, _: Uuid, _: &str, _: Value) -> io::Result<Value> {
        panic!("an invalid selection must not be signed");
    }
}

#[checklist_test_pg::pg_test]
async fn source_capture_validation_runs_on_the_enrolled_broker() {
    timeout(Duration::from_secs(12), exercise()).await.unwrap();
}

async fn exercise() {
    let (socket, origin, ca, tls) = transport().await;
    let installation = Installation {
        server_id: Uuid::new_v4(),
        incarnation: Uuid::new_v4(),
    };
    let machine_id = Uuid::new_v4();
    let (server, service) = source_service(socket, &origin, &ca, tls, installation, machine_id);
    let key = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &SystemRandom::new())
        .unwrap();
    let mut binding = native_binding();
    binding.binding_scope = "codex_cli".into();
    binding.capabilities = [
        "work_submit".into(),
        "attachment_add".into(),
        "task_get".into(),
    ]
    .into();
    binding.roles = ["worker".into()].into();

    // The unextended broker takes the old forwarding path with the same arguments.
    for (with_source, expected) in [(false, "TOOL_UNAVAILABLE"), (true, "INVALID_INPUT")] {
        let mut machine = Machine::resume(
            server.clone(),
            &origin,
            installation,
            Attestor::from_pkcs8(key.as_ref()).unwrap(),
            credentials("machine", machine_id),
        )
        .unwrap();
        assert_source_selection(&mut machine, &binding, with_source, expected).await;
    }
    service.abort();
    assert!(service.await.unwrap_err().is_cancelled());
}

async fn transport() -> (
    TcpListener,
    String,
    CertifiedIssuer<'static, KeyPair>,
    RustlsConfig,
) {
    let socket = TcpListener::bind("127.0.0.1:0").unwrap();
    socket.set_nonblocking(true).unwrap();
    let origin = format!("https://{}", socket.local_addr().unwrap());
    let mut ca = CertificateParams::default();
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca = CertifiedIssuer::self_signed(ca, KeyPair::generate().unwrap()).unwrap();
    let tls_key = KeyPair::generate().unwrap();
    let cert = CertificateParams::new(vec!["127.0.0.1".into()])
        .unwrap()
        .signed_by(&tls_key, &ca)
        .unwrap();
    let tls = RustlsConfig::from_pem(
        cert.pem().into_bytes(),
        tls_key.serialize_pem().into_bytes(),
    )
    .await
    .unwrap();
    (socket, origin, ca, tls)
}

fn source_service(
    socket: TcpListener,
    origin: &str,
    ca: &CertifiedIssuer<'_, KeyPair>,
    tls: RustlsConfig,
    installation: Installation,
    machine_id: Uuid,
) -> (Server, tokio::task::JoinHandle<()>) {
    let challenge = json!(Envelope {
        v: 1,
        purpose: "agent_enroll".into(),
        server_id: installation.server_id,
        incarnation: installation.incarnation,
        origin: origin.to_owned(),
        issuer_id: machine_id.to_string(),
        issuer_generation: "1".into(),
        challenge_id: Uuid::new_v4(),
        challenge_nonce: encode_secret(&[1; 32]),
        expires_at: "2030-01-01T00:00:00Z".into(),
        method: "POST /v1/auth/agents/enroll".into(),
        project_id: None,
        command_id: Uuid::nil(),
        payload_sha256: Digest::hash(b"synthetic challenge"),
    });
    let agent = credentials("agent", Uuid::new_v4());
    let app = Router::new()
        .route(
            "/v1/auth/agents/challenge",
            post(move || async { Json(challenge) }),
        )
        .route(
            "/v1/auth/agents/enroll",
            post(move || async { Json(agent) }),
        )
        .route(
            "/mcp",
            post(|Json(call): Json<Value>| async move {
                let id = &call["id"];
                if call["method"] == "tools/list" {
                    return Json(json!({"jsonrpc":"2.0","id":id,"result":{"tools":[]}}));
                }
                assert_eq!(call["params"]["name"], "work_source_capture");
                Json(tool_error(
                    id.clone(),
                    "TOOL_UNAVAILABLE",
                    "Tool unavailable",
                    None,
                ))
            }),
        );
    let service = tokio::spawn(async move {
        axum_server::from_tcp_rustls(socket, tls)
            .unwrap()
            .serve(app.into_make_service())
            .await
            .unwrap();
    });
    let server = Server::new(origin, Trust::PemRoots(ca.pem().as_bytes())).unwrap();
    (server, service)
}

async fn assert_source_selection(
    machine: &mut Machine,
    binding: &checklist_domain::identity::BrokerBinding,
    with_source: bool,
    expected: &str,
) {
    let (broker, peer) = duplex(16 * 1024);
    let (broker_input, mut broker_output) = split(broker);
    let (peer_input, peer_output) = split(peer);
    let mut broker_input = BufReader::new(broker_input);
    let peer_input = BufReader::new(peer_input);
    let channel = async {
        if with_source {
            channel::serve_with_workspace_and_source(
                machine,
                binding,
                &mut broker_input,
                &mut broker_output,
                async |_| Ok(None),
                channel::ChannelOptions {
                    verified_workspace: Some("/synthetic"),
                    source: Some(Arc::new(NoSourceProduction)),
                },
            )
            .await
        } else {
            channel::serve_with_workspace(
                machine,
                binding,
                Some("/synthetic"),
                &mut broker_input,
                &mut broker_output,
                async |_| Ok(None),
            )
            .await
        }
    };
    let peer = test_peer(peer_input, peer_output, with_source, expected);
    let (result, ()) = tokio::join!(channel, peer);
    result.unwrap();
}

async fn test_peer(
    mut peer_input: BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>,
    mut peer_output: tokio::io::WriteHalf<tokio::io::DuplexStream>,
    with_source: bool,
    expected: &str,
) {
    assert_eq!(
        channel::read_value(&mut peer_input).await.unwrap(),
        json!({"ready":true})
    );
    let mut list = json!({"id":1,"jsonrpc":"2.0","method":"tools/list"});
    channel::stamp_deadline(&mut list, Instant::now() + Duration::from_secs(5)).unwrap();
    channel::write_frame(&mut peer_output, &list).await.unwrap();
    let list = channel::read_value(&mut peer_input).await.unwrap();
    let tools = list["result"]["tools"].as_array().unwrap();
    assert_eq!(
        tools
            .iter()
            .any(|tool| tool["name"] == "work_source_capture"),
        with_source
    );

    let id = json!(2);
    let mut request = json!({"id":id,"jsonrpc":"2.0","method":"tools/call","params":{
        "name":"work_source_capture","arguments":{
            "project_id":"synthetic","task_id":"ticket","attempt_id":"none",
            "ticket_revision":1,"attempt_revision":1,
        }
    }});
    channel::stamp_deadline(&mut request, Instant::now() + Duration::from_secs(5)).unwrap();
    channel::write_frame(&mut peer_output, &request)
        .await
        .unwrap();
    let mut reply = channel::read_value(&mut peer_input).await.unwrap();
    if let Some(command) = channel::dispatched_command(&reply, &id).unwrap() {
        assert!(!with_source, "invalid selection announced a write");
        let ack = channel::dispatch_acknowledgment(&id, command);
        channel::write_frame(&mut peer_output, &ack).await.unwrap();
        reply = channel::read_value(&mut peer_input).await.unwrap();
    }
    assert_eq!(
        reply["result"]["structuredContent"]["error"]["code"],
        expected
    );
}

fn credentials(audience: &str, issuer: Uuid) -> Value {
    json!({
        "issuer_id":issuer,"issuer_generation":"1","audience":audience,"expires_in":600,
        "access_token":format!("{audience}.access.{}.{}", Uuid::new_v4(), encode_secret(&[2; 32])),
        "refresh_token":format!("{audience}.refresh.{}.{}", Uuid::new_v4(), encode_secret(&[3; 32])),
    })
}
