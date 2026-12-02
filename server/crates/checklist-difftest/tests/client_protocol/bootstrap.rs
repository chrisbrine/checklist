use super::fixture::{Tls, token};
use axum::{
    Json, Router,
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
    let code_on_server = code.clone();
    let hits = Arc::new(AtomicUsize::new(0));

    let fixture = Tls::spawn(|origin| {
        let pair = Arc::new(challenge(installation, origin, "machine_pair", PAIR_PATH));
        let agent = Arc::new(challenge(installation, origin, "agent_enroll", AGENT_PATH));
        let paired_key = Arc::new(std::sync::OnceLock::<PublicKey>::new());
        let machine_credentials = Arc::new(credentials(MACHINE, "machine"));
        Router::new()
            .route(
                "/v1/auth/machines/pair/challenge",
                post({
                    let pair = pair.clone();
                    let code_on_server = code_on_server.clone();
                    let paired_key = paired_key.clone();
                    move |headers: HeaderMap, Json(body): Json<Value>| async move {
                        assert!(headers.get("authorization").is_none());
                        assert_eq!(body["approval_id"], json!(approval));
                        assert!(body["code"] == code_on_server);
                        let public: PublicKey =
                            serde_json::from_value(body["public_key"].clone()).unwrap();
                        assert!(public.fingerprint() == expected_fingerprint);
                        assert!(paired_key.set(public).is_ok());
                        let mut challenge = json!(&*pair);
                        challenge["approval_id"] = json!(approval);
                        Json(json!({"data":challenge}))
                    }
                }),
            )
            .route(
                PAIR_PATH,
                post({
                    let paired_key = paired_key.clone();
                    let machine_credentials = machine_credentials.clone();
                    move |Json(body): Json<Value>| async move {
                        assert!(body["code"] == code_on_server);
                        assert_eq!(body["approval_id"], json!(approval));
                        let key: PublicKey =
                            serde_json::from_value(body["public_key"].clone()).unwrap();
                        assert!(key.as_bytes() == paired_key.get().unwrap().as_bytes());
                        verify_signature(&pair, &key, &body);
                        Json((*machine_credentials).clone())
                    }
                }),
            )
            .route(
                "/v1/auth/agents/challenge",
                post({
                    let agent = agent.clone();
                    let machine_credentials = machine_credentials.clone();
                    move |headers: HeaderMap, Json(body): Json<Value>| async move {
                        assert!(is_access(&headers, &machine_credentials));
                        assert_eq!(body, json!(binding()));
                        Json(json!({"data":&*agent}))
                    }
                }),
            )
            .route(
                AGENT_PATH,
                post({
                    let hits = hits.clone();
                    let machine_credentials = machine_credentials.clone();
                    move |headers: HeaderMap, Json(body): Json<Value>| async move {
                        assert!(is_access(&headers, &machine_credentials));
                        assert_eq!(body["binding"], json!(binding()));
                        verify_signature(&agent, paired_key.get().unwrap(), &body);
                        hits.fetch_add(1, Ordering::Relaxed);
                        Json(credentials("verified-session", "agent"))
                    }
                }),
            )
            .route(
                "/v1/host/deliveries/lease",
                post(
                    move |headers: HeaderMap, Json(body): Json<Value>| async move {
                        assert!(is_access(&headers, &machine_credentials));
                        assert_eq!(body, json!({"limit":1}));
                        Json(json!({"data":{"deliveries":[]}}))
                    },
                ),
            )
    })
    .await;

    let saved =
        pair_over_private_host_socket(&fixture, installation, key.as_ref(), approval, &code).await;
    let machine = Machine::resume(
        fixture.server(),
        &fixture.origin,
        installation,
        attestor,
        saved,
    )
    .unwrap();
    let enrolled = machine.enroll(&binding()).await.unwrap();
    assert_eq!(enrolled.session.origin(), fixture.origin);
    assert_eq!(hits.load(Ordering::Relaxed), 1);
    assert_eq!(
        machine.lease(json!({"limit":1})).await.unwrap()["data"]["deliveries"],
        json!([])
    );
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
            let finishes = finishes.clone();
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
        })
        .await;
        let machine = Machine::resume(
            fixture.server(),
            &fixture.origin,
            approved,
            attestor,
            credentials(MACHINE, "machine")["data"].clone(),
        )
        .unwrap();
        assert!(matches!(
            machine.enroll(&binding()).await,
            Err(Error::Invalid(_) | Error::Protocol(_))
        ));
        assert_eq!(finishes.load(Ordering::Relaxed), 0);
    }
}

const REFRESH_PATH: &str = "/v1/auth/token/refresh";

#[derive(Clone, Copy, PartialEq, Eq)]
enum RefreshMode {
    Rotate,
    LoseFirstReply,
    Refuse,
    RefuseReplay,
}

#[tokio::test]
async fn enrolled_channel_outlives_two_access_tokens_and_keeps_pending_admission() {
    exercise_renewal(RefreshMode::Rotate).await;
}

#[tokio::test]
async fn uncertain_refresh_reenrolls_with_fresh_verification_and_keeps_the_admission() {
    exercise_renewal(RefreshMode::LoseFirstReply).await;
}

#[tokio::test]
async fn refresh_refusal_reports_a_credential_error_without_dispatching() {
    exercise_renewal(RefreshMode::Refuse).await;
}

#[tokio::test]
async fn refresh_refusal_keeps_a_replay_id_absent_from_the_pending_map() {
    exercise_renewal(RefreshMode::RefuseReplay).await;
}

#[tokio::test]
async fn broker_refuses_an_expired_write_and_a_late_dispatch_acknowledgment() {
    let (mut shim, host, command, attempts) = deadline_channel(Duration::ZERO).await;
    let mut request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
        "name":"fixture_write","arguments":{}
    }});
    request["broker_deadline_ms"] = json!(deadline_ms(Duration::ZERO));
    let expired = channel_exchange(&mut shim, &request).await;
    assert_eq!(expired["error"]["code"], -32000);
    assert_eq!(attempts.load(Ordering::Relaxed), 0);

    request["id"] = json!(2);
    request["broker_deadline_ms"] = json!(deadline_ms(Duration::from_secs(1)));
    shim.write_all(format!("{request}\n").as_bytes())
        .await
        .unwrap();
    let notice = channel_frame(&mut shim).await;
    assert_eq!(notice["dispatch_command_id"], json!(command));
    let expired = channel_frame(&mut shim).await;
    assert_eq!(expired["error"]["code"], -32000);
    assert_eq!(attempts.load(Ordering::Relaxed), 0);
    let acknowledgment = json!({"id":request["id"],"acknowledged_command_id":command});
    let _ = shim
        .write_all(format!("{acknowledgment}\n").as_bytes())
        .await;
    drop(shim);
    timeout(Duration::from_secs(5), host)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(attempts.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn replay_keeps_its_id_when_the_broker_deadline_expires_during_catalog_lookup() {
    let (mut shim, host, command, attempts) = deadline_channel(Duration::from_millis(650)).await;
    let reply = channel_exchange(
        &mut shim,
        &json!({
            "jsonrpc":"2.0","id":1,"method":"tools/call",
            "broker_deadline_ms":deadline_ms(Duration::from_millis(400)),
            "params":{"name":"message_send","arguments":{"command_id":command}}
        }),
    )
    .await;
    assert_unknown(&reply, command);
    assert_eq!(attempts.load(Ordering::Relaxed), 0);
    drop(shim);
    timeout(Duration::from_secs(5), host)
        .await
        .unwrap()
        .unwrap();
}

async fn deadline_channel(
    catalog_delay: Duration,
) -> (
    BufReader<UnixStream>,
    tokio::task::JoinHandle<()>,
    Uuid,
    Arc<AtomicUsize>,
) {
    let fixture = DeadlineFixture::start(catalog_delay).await;
    let command = fixture.command;
    let attempts = fixture.attempts.clone();
    let (broker, shim) = UnixStream::pair().unwrap();
    let host = tokio::spawn(async move {
        let (reader, mut writer) = broker.into_split();
        let _ = fixture
            .serve(&mut BufReader::new(reader), &mut writer)
            .await;
    });
    let mut shim = BufReader::new(shim);
    assert_eq!(channel_frame(&mut shim).await, json!({"ready":true}));
    (shim, host, command, attempts)
}

pub(super) struct DeadlineFixture {
    tls: Tls,
    machine: Machine,
    command: Uuid,
    pub attempts: Arc<AtomicUsize>,
    pub catalog_started: Arc<Notify>,
}

impl DeadlineFixture {
    pub async fn start(catalog_delay: Duration) -> Self {
        let command = Uuid::new_v4();
        let installation = installation();
        let key =
            EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &SystemRandom::new())
                .unwrap();
        let attestor = Attestor::from_pkcs8(key.as_ref()).unwrap();
        let attempts = Arc::new(AtomicUsize::new(0));
        let catalog_started = Arc::new(Notify::new());
        let tls = Tls::spawn(|origin| {
            let envelope = challenge(installation, origin, "agent_enroll", AGENT_PATH);
            let attempts = attempts.clone();
            let catalog_started = catalog_started.clone();
            Router::new()
                .route(
                    "/v1/auth/agents/challenge",
                    post(move || async move { Json(json!({"data":envelope})) }),
                )
                .route(
                    AGENT_PATH,
                    post(|| async { Json(credentials("verified-session", "agent")) }),
                )
                .route(
                    "/v1/command-admissions",
                    post(move || async move {
                        Json(json!({"command_id":command,"command_admission":"fixture-proof"}))
                    }),
                )
                .route(
                    "/mcp",
                    post(move |Json(request): Json<Value>| async move {
                        let id = &request["id"];
                        let result = if request["method"] == "tools/list" {
                            catalog_started.notify_one();
                            tokio::time::sleep(catalog_delay).await;
                            json!({"tools":[{"name":"fixture_write"},{"name":"message_send"}]})
                        } else {
                            attempts.fetch_add(1, Ordering::Relaxed);
                            json!({"isError":false,"structuredContent":{
                                "command_id":command,"command_outcome":"succeeded"
                            }})
                        };
                        Json(json!({"jsonrpc":"2.0","id":id,"result":result}))
                    }),
                )
        })
        .await;
        let machine = Machine::resume(
            tls.server(),
            &tls.origin,
            installation,
            attestor,
            credentials(MACHINE, "machine")["data"].clone(),
        )
        .unwrap();
        Self {
            tls,
            machine,
            command,
            attempts,
            catalog_started,
        }
    }

    pub fn origin(&self) -> &str {
        &self.tls.origin
    }

    pub async fn serve(
        mut self,
        reader: &mut (impl tokio::io::AsyncBufRead + Unpin),
        writer: &mut (impl tokio::io::AsyncWrite + Unpin),
    ) -> std::io::Result<()> {
        checklist_client::commands::mcp::channel::serve(
            &mut self.machine,
            &binding(),
            reader,
            writer,
            async |_| Ok(None),
        )
        .await
    }
}

fn deadline_ms(time_left: Duration) -> u64 {
    (SystemTime::now().duration_since(UNIX_EPOCH).unwrap() + time_left)
        .as_millis()
        .try_into()
        .unwrap()
}

async fn channel_exchange(shim: &mut BufReader<UnixStream>, request: &Value) -> Value {
    shim.write_all(format!("{request}\n").as_bytes())
        .await
        .unwrap();
    channel_frame(shim).await
}

fn assert_unknown(reply: &Value, command: Uuid) {
    let data = &reply["result"]["structuredContent"];
    assert_eq!(data["error"]["code"], "COMMAND_OUTCOME_UNKNOWN");
    assert_eq!(data["command_id"], json!(command));
    assert_eq!(data["command_outcome"], "unknown");
}

async fn exercise_renewal(mode: RefreshMode) {
    let key = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &SystemRandom::new())
        .unwrap();
    let attestor = Attestor::from_pkcs8(key.as_ref()).unwrap();
    let signer = EcdsaKeyPair::from_pkcs8(
        &ECDSA_P256_SHA256_FIXED_SIGNING,
        key.as_ref(),
        &SystemRandom::new(),
    )
    .unwrap();
    use ring::signature::KeyPair;
    let public = PublicKey::from_sec1(signer.public_key().as_ref()).unwrap();
    let installation = installation();
    let mut live = credentials("verified-session", "agent");
    live["data"]["expires_in"] = json!(2);
    let live = Arc::new(Mutex::new((live, Instant::now())));
    let refreshes = Arc::new(AtomicUsize::new(0));
    let enrollments = Arc::new(AtomicUsize::new(0));
    let verifications = Arc::new(AtomicUsize::new(0));
    let command = Uuid::new_v4();
    let attempts = Arc::new(AtomicUsize::new(0));

    let fixture = Tls::spawn(|origin| {
        let origin = origin.to_owned();
        let refresh_challenge = Arc::new(Mutex::new(None));
        let enroll_challenge = Arc::new(Mutex::new(None));
        let enroll_origin = origin.clone();
        Router::new()
            .route("/v1/auth/agents/challenge", post({
                let enroll_challenge = enroll_challenge.clone();
                move || async move {
                    let envelope = challenge(installation, &enroll_origin, "agent_enroll", AGENT_PATH);
                    *enroll_challenge.lock().unwrap() = Some(envelope.clone());
                    Json(json!({"data":envelope}))
                }
            }))
            .route(AGENT_PATH, post({
                let live = live.clone();
                let enrollments = enrollments.clone();
                move |Json(body): Json<Value>| async move {
                    assert_eq!(body["binding"], json!(binding()));
                    verify_signature(&enroll_challenge.lock().unwrap().take().unwrap(), &public, &body);
                    enrollments.fetch_add(1, Ordering::Relaxed);
                    let mut next = credentials("verified-session", "agent");
                    next["data"]["expires_in"] = json!(2);
                    *live.lock().unwrap() = (next.clone(), Instant::now());
                    Json(next)
                }
            }))
            .route("/v1/auth/token/challenge", post({
                let refresh_challenge = refresh_challenge.clone();
                let live = live.clone();
                move |headers: HeaderMap| async move {
                    assert_refresh(&headers, &live.lock().unwrap().0);
                    let mut envelope = challenge(installation, &origin, "token_refresh", REFRESH_PATH);
                    envelope.issuer_id = "verified-session".to_owned();
                    *refresh_challenge.lock().unwrap() = Some(envelope.clone());
                    Json(json!({"data":envelope}))
                }
            }))
            .route(REFRESH_PATH, post({
                let live = live.clone();
                let refreshes = refreshes.clone();
                move |headers: HeaderMap, Json(body): Json<Value>| async move {
                    let mut live = live.lock().unwrap();
                    assert!(live.1.elapsed() < Duration::from_secs(2), "refresh started after expiry");
                    assert_refresh(&headers, &live.0);
                    assert_eq!(body["binding"], json!(binding()));
                    verify_signature(&refresh_challenge.lock().unwrap().take().unwrap(), &public, &body);
                    let rotations = refreshes.fetch_add(1, Ordering::Relaxed);
                    if matches!(mode, RefreshMode::Refuse | RefreshMode::RefuseReplay) {
                        return StatusCode::FORBIDDEN.into_response();
                    }
                    let mut next = credentials("verified-session", "agent");
                    next["data"]["expires_in"] = json!(2);
                    *live = (next.clone(), Instant::now());
                    if mode == RefreshMode::LoseFirstReply && rotations == 0 {
                        return StatusCode::SERVICE_UNAVAILABLE.into_response();
                    }
                    Json(next).into_response()
                }
            }))
            .route("/v1/command-admissions", post(move || async move {
                Json(json!({"command_id":command,"command_admission":"fixture-proof"}))
            }))
            .route("/mcp", post({
                let live = live.clone();
                let attempts = attempts.clone();
                move |headers: HeaderMap, Json(request): Json<Value>| async move {
                    let live = live.lock().unwrap();
                    assert!(is_access(&headers, &live.0));
                    assert!(live.1.elapsed() < Duration::from_secs(2));
                    let id = &request["id"];
                    if request["method"] == "tools/list" {
                        return Json(json!({"jsonrpc":"2.0","id":id,"result":{"tools":[{
                            "name":"fixture_write","annotations":{"readOnlyHint":false},
                            "inputSchema":{"type":"object","properties":{},"additionalProperties":false}
                        }]}})).into_response();
                    }
                    assert_eq!(request["params"]["_meta"]["checklist/command-id"], json!(command));
                    assert!(request["params"]["_meta"]["checklist/command-admission"] == "fixture-proof");
                    if attempts.fetch_add(1, Ordering::Relaxed) < 2 {
                        return StatusCode::SERVICE_UNAVAILABLE.into_response();
                    }
                    Json(json!({"jsonrpc":"2.0","id":id,"result":{"isError":false,
                        "structuredContent":{"command_id":command,"command_outcome":"succeeded"}
                    }})).into_response()
                }
            }))
    }).await;
    let mut machine = Machine::resume(
        fixture.server(),
        &fixture.origin,
        installation,
        attestor,
        credentials(MACHINE, "machine")["data"].clone(),
    )
    .unwrap();
    let (broker, shim) = UnixStream::pair().unwrap();
    let host = tokio::spawn({
        let verifications = verifications.clone();
        async move {
            use checklist_client::commands::mcp::channel::serve;
            let (reader, mut writer) = broker.into_split();
            serve(
                &mut machine,
                &binding(),
                &mut BufReader::new(reader),
                &mut writer,
                move |reenroll: bool| {
                    verifications.fetch_add(1, Ordering::Relaxed);
                    let current = reenroll.then(|| credentials(MACHINE, "machine")["data"].clone());
                    std::future::ready(Ok(current))
                },
            )
            .await
            .unwrap();
        }
    });
    let mut shim = BufReader::new(shim);
    assert_eq!(broker_reply(&mut shim).await, json!({"ready":true}));
    let mut request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
        "name":"fixture_write","arguments":{}
    }});
    request["broker_deadline_ms"] = json!(deadline_ms(Duration::from_secs(5)));
    shim.get_mut()
        .write_all(format!("{request}\n").as_bytes())
        .await
        .unwrap();
    let lost = broker_reply(&mut shim).await;
    assert_eq!(
        lost["result"]["structuredContent"]["command_id"],
        json!(command)
    );
    assert_eq!(
        lost["result"]["structuredContent"]["command_outcome"],
        "unknown"
    );

    let wait = match mode {
        RefreshMode::Rotate => Duration::from_millis(4200),
        _ => Duration::from_millis(1300),
    };
    tokio::time::sleep(wait).await;
    request["id"] = json!(2);
    request["broker_deadline_ms"] = json!(deadline_ms(Duration::from_secs(5)));
    let unfamiliar = Uuid::new_v4();
    if mode == RefreshMode::Refuse {
        // This is a different intent and never reaches the server.
        request["params"]["arguments"]["new"] = json!(true);
    } else if mode == RefreshMode::RefuseReplay {
        request["params"]["name"] = json!("message_send");
        request["params"]["arguments"]["command_id"] = json!(unfamiliar);
    } else {
        request["params"]["_meta"]["checklist/command-id"] = json!(command);
    }
    shim.get_mut()
        .write_all(format!("{request}\n").as_bytes())
        .await
        .unwrap();
    let replay = broker_reply(&mut shim).await;
    let data = &replay["result"]["structuredContent"];
    match mode {
        RefreshMode::Rotate => {
            assert_eq!(data["command_outcome"], "succeeded");
            assert_eq!(attempts.load(Ordering::Relaxed), 3);
            assert_eq!(enrollments.load(Ordering::Relaxed), 1);
            assert!(refreshes.load(Ordering::Relaxed) >= 2);
            assert_eq!(
                verifications.load(Ordering::Relaxed),
                refreshes.load(Ordering::Relaxed)
            );
        }
        RefreshMode::LoseFirstReply => {
            assert_eq!(data["command_outcome"], "succeeded");
            assert_eq!(attempts.load(Ordering::Relaxed), 3);
            assert_eq!(enrollments.load(Ordering::Relaxed), 2);
            assert_eq!(refreshes.load(Ordering::Relaxed), 1);
            assert_eq!(verifications.load(Ordering::Relaxed), 2);
        }
        RefreshMode::Refuse | RefreshMode::RefuseReplay => {
            if mode == RefreshMode::Refuse {
                assert_eq!(data["error"]["code"], "SESSION_REFRESH_FAILED");
                assert!(data.get("command_id").is_none());
            } else {
                assert_unknown(&replay, unfamiliar);
            }
            assert_eq!(attempts.load(Ordering::Relaxed), 2);
            assert_eq!(enrollments.load(Ordering::Relaxed), 1);
        }
    }
    drop(shim);
    timeout(Duration::from_secs(5), host)
        .await
        .unwrap()
        .unwrap();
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
