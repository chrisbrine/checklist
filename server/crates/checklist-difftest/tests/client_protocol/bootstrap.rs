use super::fixture::{Tls, token};
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::post,
};
use checklist_client::commands::{
    Attestor, BrokerBinding, Digest, Error, Installation, Machine, encode_secret,
};
use checklist_domain::identity::{Envelope, PublicKey, Signature};
use ring::{
    rand::SystemRandom,
    signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair},
};
use serde_json::{Value, json};
use std::{
    os::{fd::OwnedFd, unix::net::UnixStream as StdUnixStream},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
    sync::Notify,
    time::timeout,
};
use uuid::Uuid;

const MACHINE: &str = "machine-client-fixture";
const PAIR_PATH: &str = "/v1/auth/machines/pair";
const AGENT_PATH: &str = "/v1/auth/agents/enroll";

fn binding() -> BrokerBinding {
    BrokerBinding {
        provider: "codex".to_owned(),
        native_installation: "synthetic-provider".to_owned(),
        conversation: "verified-conversation".to_owned(),
        subagent: None,
        parent_session: None,
        workspace_id: "workspace-1".to_owned(),
        root_ref: "root-ref-1".to_owned(),
        root_fingerprint: Digest::hash(b"verified root"),
        binding_scope: "scope-1".to_owned(),
        roles: ["worker".to_owned()].into_iter().collect(),
        capabilities: ["message_send".to_owned()].into_iter().collect(),
    }
}

fn challenge(installation: Installation, origin: &str, purpose: &str, endpoint: &str) -> Envelope {
    Envelope {
        v: 1,
        purpose: purpose.to_owned(),
        server_id: installation.server_id,
        incarnation: installation.incarnation,
        origin: origin.to_owned(),
        issuer_id: MACHINE.to_owned(),
        issuer_generation: "1".to_owned(),
        challenge_id: Uuid::new_v4(),
        challenge_nonce: encode_secret(&[9; 32]),
        expires_at: "2099-01-01T00:00:00Z".to_owned(),
        method: format!("POST {endpoint}"),
        project_id: None,
        command_id: Uuid::nil(),
        payload_sha256: Digest::hash(purpose.as_bytes()),
    }
}

fn verify_signature(challenge: &Envelope, public: &PublicKey, body: &Value) {
    let mut envelope = challenge.clone();
    assert_eq!(body["challenge_id"], json!(envelope.challenge_id));
    envelope.command_id = serde_json::from_value(body["command_id"].clone()).unwrap();
    assert_eq!(envelope.command_id.get_version_num(), 4);
    let signature = Signature::parse(body["signature"].as_str().unwrap()).unwrap();
    assert!(public.verify(&envelope, &signature).is_ok());
}

fn credentials(issuer: &str, audience: &str) -> Value {
    json!({"data":{
        "issuer_id":issuer, "issuer_generation":"1", "audience":audience,
        "access_token":token(audience,"access",1), "refresh_token":token(audience,"refresh",2),
        "expires_in":600
    }})
}

fn installation() -> Installation {
    Installation {
        server_id: Uuid::new_v4(),
        incarnation: Uuid::new_v4(),
    }
}

#[tokio::test]
async fn broker_pairs_a_machine_and_signs_the_exact_conversation_challenge() {
    let key = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &SystemRandom::new())
        .unwrap();
    let attestor = Attestor::from_pkcs8(key.as_ref()).unwrap();
    let expected_fingerprint = attestor.fingerprint();
    let installation = installation();
    let approval = Uuid::new_v4();
    let code = encode_secret(&[4; 32]);
    let hits = Arc::new(AtomicUsize::new(0));
    let fixture = Tls::spawn(|origin| {
        let state = PairingFixture {
            pair: challenge(installation, origin, "machine_pair", PAIR_PATH),
            agent: challenge(installation, origin, "agent_enroll", AGENT_PATH),
            paired_key: std::sync::OnceLock::new(),
            machine_credentials: credentials(MACHINE, "machine"),
            code: code.clone(),
            approval,
            expected_fingerprint,
            hits: hits.clone(),
        };
        pairing_router(state)
    })
    .await;

    let saved =
        pair_over_private_host_socket(&fixture, installation, key.as_ref(), approval, &code).await;
    let mut machine = Machine::resume(
        fixture.server(),
        &fixture.origin,
        installation,
        attestor,
        saved,
    )
    .unwrap();
    let (enrolled, ready) = broker_enrollment(&mut machine).await;
    enrolled.unwrap();
    assert_eq!(ready, Some(json!({"ready":true})));
    assert_eq!(hits.load(Ordering::Relaxed), 1);
    assert_eq!(
        machine.lease(json!({"limit":1})).await.unwrap()["data"]["deliveries"],
        json!([])
    );
}

async fn broker_enrollment(machine: &mut Machine) -> (std::io::Result<()>, Option<Value>) {
    use checklist_client::commands::mcp::channel::{decode_frame, read_frame, serve};

    let (broker, shim) = UnixStream::pair().unwrap();
    let host = async move {
        let (reader, mut writer) = broker.into_split();
        serve(
            machine,
            &binding(),
            &mut BufReader::new(reader),
            &mut writer,
            async |_| Ok(None),
        )
        .await
    };
    let ready = async move {
        read_frame(&mut BufReader::new(shim), 512)
            .await
            .unwrap()
            .map(|frame| decode_frame(&frame).unwrap())
    };
    timeout(Duration::from_secs(5), async { tokio::join!(host, ready) })
        .await
        .unwrap()
}

struct PairingFixture {
    pair: Envelope,
    agent: Envelope,
    paired_key: std::sync::OnceLock<PublicKey>,
    machine_credentials: Value,
    code: String,
    approval: Uuid,
    expected_fingerprint: Digest,
    hits: Arc<AtomicUsize>,
}

fn pairing_router(state: PairingFixture) -> Router {
    Router::new()
        .route("/v1/auth/machines/pair/challenge", post(pairing_challenge))
        .route(PAIR_PATH, post(complete_pairing))
        .route("/v1/auth/agents/challenge", post(agent_challenge))
        .route(AGENT_PATH, post(complete_enrollment))
        .route("/v1/host/deliveries/lease", post(check_machine_lease))
        .with_state(Arc::new(state))
}

async fn pairing_challenge(
    State(state): State<Arc<PairingFixture>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Json<Value> {
    assert!(headers.get("authorization").is_none());
    assert_eq!(body["approval_id"], json!(state.approval));
    assert!(body["code"] == state.code);
    let public: PublicKey = serde_json::from_value(body["public_key"].clone()).unwrap();
    assert!(public.fingerprint() == state.expected_fingerprint);
    assert!(state.paired_key.set(public).is_ok());
    let mut challenge = json!(state.pair);
    challenge["approval_id"] = json!(state.approval);
    Json(json!({"data":challenge}))
}

async fn complete_pairing(
    State(state): State<Arc<PairingFixture>>,
    Json(body): Json<Value>,
) -> Json<Value> {
    assert!(body["code"] == state.code);
    assert_eq!(body["approval_id"], json!(state.approval));
    let key: PublicKey = serde_json::from_value(body["public_key"].clone()).unwrap();
    assert!(key.as_bytes() == state.paired_key.get().unwrap().as_bytes());
    verify_signature(&state.pair, &key, &body);
    Json(state.machine_credentials.clone())
}

async fn agent_challenge(
    State(state): State<Arc<PairingFixture>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Json<Value> {
    assert!(is_access(&headers, &state.machine_credentials));
    assert_eq!(body, json!(binding()));
    Json(json!({"data":state.agent}))
}

async fn complete_enrollment(
    State(state): State<Arc<PairingFixture>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Json<Value> {
    assert!(is_access(&headers, &state.machine_credentials));
    assert_eq!(body["binding"], json!(binding()));
    verify_signature(&state.agent, state.paired_key.get().unwrap(), &body);
    state.hits.fetch_add(1, Ordering::Relaxed);
    Json(credentials("verified-session", "agent"))
}

async fn check_machine_lease(
    State(state): State<Arc<PairingFixture>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Json<Value> {
    assert!(is_access(&headers, &state.machine_credentials));
    assert_eq!(body, json!({"limit":1}));
    Json(json!({"data":{"deliveries":[]}}))
}

async fn pair_over_private_host_socket(
    fixture: &Tls,
    installation: Installation,
    key: &[u8],
    approval: Uuid,
    code: &str,
) -> Value {
    let (control, host) = StdUnixStream::pair().unwrap();
    let host = Command::new(super::stdio::binary())
        .args(["--server", &fixture.origin, "host"])
        .stdin(Stdio::from(OwnedFd::from(host)))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    control.set_nonblocking(true).unwrap();
    let mut control = BufReader::new(UnixStream::from_std(control).unwrap());
    let provision = json!({
        "origin":fixture.origin, "ca_pem":fixture.roots, "attestor_pkcs8":key,
        "installation":{"server_id":installation.server_id,"incarnation":installation.incarnation},
        "enrollment":{"kind":"pair","approval_id":approval,"code":code},"action":{"kind":"pair"}
    });
    control
        .get_mut()
        .write_all(format!("{provision}\n").as_bytes())
        .await
        .unwrap();
    let mut line = String::new();
    let result = timeout(Duration::from_secs(10), control.read_line(&mut line)).await;
    drop(control);
    let output = host.wait_with_output().unwrap();
    assert!(
        result.unwrap().unwrap() > 0,
        "the host did not send a pairing receipt"
    );
    assert!(output.status.success());
    assert!(output.stdout.is_empty());
    serde_json::from_str(&line).unwrap()
}

fn is_access(headers: &HeaderMap, credentials: &Value) -> bool {
    let expected = format!(
        "Bearer {}",
        credentials["data"]["access_token"].as_str().unwrap()
    );
    headers
        .get("authorization")
        .is_some_and(|header| header == expected.as_str())
}

#[tokio::test]
async fn broker_refuses_to_sign_for_a_different_origin_or_incarnation() {
    for change_origin in [false, true] {
        let key =
            EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &SystemRandom::new())
                .unwrap();
        let attestor = Attestor::from_pkcs8(key.as_ref()).unwrap();
        let approved = installation();
        let other = installation();
        let finishes = Arc::new(AtomicUsize::new(0));
        let fixture = Tls::spawn(|origin| {
            mismatched_challenge_router(origin, approved, other, change_origin, finishes.clone())
        })
        .await;
        let mut machine = Machine::resume(
            fixture.server(),
            &fixture.origin,
            approved,
            attestor,
            credentials(MACHINE, "machine")["data"].clone(),
        )
        .unwrap();
        let (result, ready) = broker_enrollment(&mut machine).await;
        let error = result.unwrap_err();
        assert!(matches!(
            error
                .get_ref()
                .and_then(|error| error.downcast_ref::<Error>()),
            Some(Error::Invalid(_) | Error::Protocol(_))
        ));
        assert!(ready.is_none());
        assert_eq!(finishes.load(Ordering::Relaxed), 0);
    }
}

fn mismatched_challenge_router(
    origin: &str,
    approved: Installation,
    other: Installation,
    change_origin: bool,
    finishes: Arc<AtomicUsize>,
) -> Router {
    let challenge = challenge(
        if change_origin { approved } else { other },
        if change_origin {
            "https://different.test"
        } else {
            origin
        },
        "agent_enroll",
        AGENT_PATH,
    );
    Router::new()
        .route(
            "/v1/auth/agents/challenge",
            post(move || async move { Json(json!({"data":challenge})) }),
        )
        .route(
            AGENT_PATH,
            post(move || async move {
                finishes.fetch_add(1, Ordering::Relaxed);
                Json(credentials("verified-session", "agent"))
            }),
        )
}

const REFRESH_PATH: &str = "/v1/auth/token/refresh";

#[path = "bootstrap_continuity.rs"]
mod bootstrap_continuity;
pub(super) use bootstrap_continuity::DeadlineFixture;

#[tokio::test]
async fn enrolled_channel_outlives_two_access_tokens_and_keeps_pending_admission() {
    bootstrap_continuity::enrolled_channel_outlives_two_access_tokens_and_keeps_pending_admission()
        .await;
}

#[tokio::test]
async fn uncertain_refresh_reenrolls_with_fresh_verification_and_keeps_the_admission() {
    bootstrap_continuity::uncertain_refresh_reenrolls_with_fresh_verification_and_keeps_the_admission().await;
}

#[tokio::test]
async fn refresh_refusal_reports_a_credential_error_without_dispatching() {
    bootstrap_continuity::refresh_refusal_reports_a_credential_error_without_dispatching().await;
}

#[tokio::test]
async fn refresh_refusal_keeps_a_replay_id_absent_from_the_pending_map() {
    bootstrap_continuity::refresh_refusal_keeps_a_replay_id_absent_from_the_pending_map().await;
}

#[tokio::test]
async fn broker_refuses_an_expired_write_and_a_late_dispatch_acknowledgment() {
    bootstrap_continuity::broker_refuses_an_expired_write_and_a_late_dispatch_acknowledgment()
        .await;
}

#[tokio::test]
async fn replay_keeps_its_id_when_the_broker_deadline_expires_during_catalog_lookup() {
    bootstrap_continuity::replay_keeps_its_id_when_the_broker_deadline_expires_during_catalog_lookup().await;
}

async fn broker_reply(shim: &mut BufReader<UnixStream>) -> Value {
    loop {
        let reply = channel_frame(shim).await;
        let Some(command) = reply.get("dispatch_command_id") else {
            return reply;
        };
        let acknowledgment = json!({"id":reply["id"],"acknowledged_command_id":command});
        shim.write_all(format!("{acknowledgment}\n").as_bytes())
            .await
            .unwrap();
    }
}

async fn channel_frame(shim: &mut BufReader<UnixStream>) -> Value {
    let mut line = String::new();
    let bytes = timeout(Duration::from_secs(5), shim.read_line(&mut line))
        .await
        .unwrap()
        .unwrap();
    assert_ne!(bytes, 0, "enrolled broker closed its channel");
    serde_json::from_str(&line).unwrap()
}

fn assert_refresh(headers: &HeaderMap, credentials: &Value) {
    let expected = format!(
        "Bearer {}",
        credentials["data"]["refresh_token"].as_str().unwrap()
    );
    assert!(
        headers
            .get("authorization")
            .is_some_and(|header| header == expected.as_str())
    );
}

#[path = "identity_send.rs"]
mod identity_send;

#[path = "staged_send.rs"]
mod staged_send;
