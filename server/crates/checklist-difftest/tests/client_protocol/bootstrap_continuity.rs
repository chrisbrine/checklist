use super::*;
use axum::response::Response;
use checklist_client::commands::mcp::channel::write_frame;

#[derive(Clone, Copy, PartialEq, Eq)]
enum RefreshMode {
    Rotate,
    LoseFirstReply,
    Refuse,
    RefuseReplay,
    RefuseIdle,
    RefuseIdleNoCapture,
}

pub(super) async fn enrolled_channel_outlives_two_access_tokens_and_keeps_pending_admission() {
    exercise_renewal(RefreshMode::Rotate).await;
}

pub(super) async fn uncertain_refresh_reenrolls_with_fresh_verification_and_keeps_the_admission() {
    exercise_renewal(RefreshMode::LoseFirstReply).await;
}

pub(super) async fn refresh_refusal_reports_a_credential_error_without_dispatching() {
    exercise_renewal(RefreshMode::Refuse).await;
}

pub(super) async fn refresh_refusal_keeps_a_replay_id_absent_from_the_pending_map() {
    exercise_renewal(RefreshMode::RefuseReplay).await;
}

#[tokio::test]
async fn live_mac_channel_closes_while_idle_after_remote_refresh_refusal() {
    exercise_renewal(RefreshMode::RefuseIdle).await;
}

#[tokio::test]
async fn linux_supervisor_without_capture_closes_while_idle_after_remote_refresh_refusal() {
    exercise_renewal(RefreshMode::RefuseIdleNoCapture).await;
}

pub(super) async fn broker_refuses_an_expired_write_and_a_late_dispatch_acknowledgment() {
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

pub(super) async fn replay_keeps_its_id_when_the_broker_deadline_expires_during_catalog_lookup() {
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

pub(crate) struct DeadlineFixture {
    tls: Tls,
    machine: Machine,
    command: Uuid,
    pub attempts: Arc<AtomicUsize>,
    pub catalog_started: Arc<Notify>,
}

impl DeadlineFixture {
    pub(crate) async fn start(catalog_delay: Duration) -> Self {
        Self::with_held_write(catalog_delay, None).await
    }

    async fn with_held_write(catalog_delay: Duration, held_write: Option<Arc<HeldWrite>>) -> Self {
        let command = Uuid::new_v4();
        let installation = installation();
        let key =
            EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &SystemRandom::new())
                .unwrap();
        let attestor = Attestor::from_pkcs8(key.as_ref()).unwrap();
        let attempts = Arc::new(AtomicUsize::new(0));
        let catalog_started = Arc::new(Notify::new());
        let tls = Tls::spawn(|origin| {
            deadline_router(
                installation,
                origin,
                DeadlineState {
                    command,
                    attempts: attempts.clone(),
                    catalog_started: catalog_started.clone(),
                    catalog_delay,
                    held_write,
                },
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

    pub(crate) fn origin(&self) -> &str {
        &self.tls.origin
    }

    pub(crate) async fn serve(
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

#[derive(Clone)]
struct DeadlineState {
    command: Uuid,
    attempts: Arc<AtomicUsize>,
    catalog_started: Arc<Notify>,
    catalog_delay: Duration,
    held_write: Option<Arc<HeldWrite>>,
}

#[derive(Default)]
struct HeldWrite {
    started: Notify,
    release: Notify,
    response: Mutex<Option<StatusCode>>,
}

fn deadline_router(installation: Installation, origin: &str, state: DeadlineState) -> Router {
    let command = state.command;
    let envelope = challenge(installation, origin, "agent_enroll", AGENT_PATH);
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
        .route("/mcp", post(deadline_request))
        .with_state(state)
}

async fn deadline_request(
    State(DeadlineState {
        command,
        attempts,
        catalog_started,
        catalog_delay,
        held_write,
    }): State<DeadlineState>,
    Json(request): Json<Value>,
) -> Response {
    let id = &request["id"];
    let result = if request["method"] == "tools/list" {
        catalog_started.notify_one();
        tokio::time::sleep(catalog_delay).await;
        json!({"tools":[{"name":"fixture_write"},{"name":"message_send"}]})
    } else {
        if attempts.fetch_add(1, Ordering::Relaxed) == 0
            && let Some(write) = held_write
        {
            write.started.notify_one();
            write.release.notified().await;
            return write
                .response
                .lock()
                .unwrap()
                .unwrap_or(StatusCode::SERVICE_UNAVAILABLE)
                .into_response();
        }
        json!({"isError":false,"structuredContent":{
            "command_id":command,"command_outcome":"succeeded"
        }})
    };
    Json(json!({"jsonrpc":"2.0","id":id,"result":result})).into_response()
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
    let live = Mutex::new((live, Instant::now()));
    let command = Uuid::new_v4();
    let state = Arc::new(RenewalFixture {
        installation,
        public,
        live,
        mode,
        command,
        refresh_challenge: Mutex::new(None),
        enroll_challenge: Mutex::new(None),
        refreshes: AtomicUsize::new(0),
        request_queued: Notify::new(),
        enrollments: AtomicUsize::new(0),
        verifications: AtomicUsize::new(0),
        attempts: AtomicUsize::new(0),
    });
    let fixture = Tls::spawn(|origin| renewal_router(origin, state.clone())).await;
    let machine = Machine::resume(
        fixture.server(),
        &fixture.origin,
        installation,
        attestor,
        credentials(MACHINE, "machine")["data"].clone(),
    )
    .unwrap();
    let (broker, shim) = UnixStream::pair().unwrap();
    let host = tokio::spawn(serve_renewed_channel(machine, broker, state.clone()));
    let mut shim = BufReader::new(shim);
    if matches!(
        mode,
        RefreshMode::RefuseIdle | RefreshMode::RefuseIdleNoCapture
    ) {
        check_idle_refusal(&mut shim, &state).await;
    } else {
        let request = check_initial_unknown(&mut shim, command).await;
        let (replay, unfamiliar) = send_after_refresh(&mut shim, &state, command, request).await;
        check_refresh_result(&state, &replay, unfamiliar);
    }
    drop(shim);
    timeout(Duration::from_secs(5), host)
        .await
        .unwrap()
        .unwrap();
}

struct RenewalFixture {
    installation: Installation,
    public: PublicKey,
    live: Mutex<(Value, Instant)>,
    mode: RefreshMode,
    command: Uuid,
    refresh_challenge: Mutex<Option<Envelope>>,
    enroll_challenge: Mutex<Option<Envelope>>,
    refreshes: AtomicUsize,
    request_queued: Notify,
    enrollments: AtomicUsize,
    verifications: AtomicUsize,
    attempts: AtomicUsize,
}

fn renewal_router(origin: &str, state: Arc<RenewalFixture>) -> Router {
    let command = state.command;
    Router::new()
        .route("/v1/auth/agents/challenge", post(renewal_enroll_challenge))
        .route("/v1/auth/token/challenge", post(renewal_refresh_challenge))
        .with_state((state.clone(), origin.to_owned()))
        .route(AGENT_PATH, post(renewal_enroll))
        .route(REFRESH_PATH, post(renewal_refresh))
        .route("/mcp", post(renewal_mcp))
        .with_state(state)
        .route(
            "/v1/command-admissions",
            post(move || async move {
                Json(json!({"command_id":command,"command_admission":"fixture-proof"}))
            }),
        )
}

async fn renewal_enroll_challenge(
    State((state, origin)): State<(Arc<RenewalFixture>, String)>,
) -> Json<Value> {
    let envelope = challenge(state.installation, &origin, "agent_enroll", AGENT_PATH);
    *state.enroll_challenge.lock().unwrap() = Some(envelope.clone());
    Json(json!({"data":envelope}))
}

async fn renewal_enroll(
    State(state): State<Arc<RenewalFixture>>,
    Json(body): Json<Value>,
) -> Json<Value> {
    assert_eq!(body["binding"], json!(binding()));
    verify_signature(
        &state.enroll_challenge.lock().unwrap().take().unwrap(),
        &state.public,
        &body,
    );
    state.enrollments.fetch_add(1, Ordering::Relaxed);
    let mut next = credentials("verified-session", "agent");
    next["data"]["expires_in"] = json!(2);
    *state.live.lock().unwrap() = (next.clone(), Instant::now());
    Json(next)
}

async fn renewal_refresh_challenge(
    State((state, origin)): State<(Arc<RenewalFixture>, String)>,
    headers: HeaderMap,
) -> Json<Value> {
    assert_refresh(&headers, &state.live.lock().unwrap().0);
    let mut envelope = challenge(state.installation, &origin, "token_refresh", REFRESH_PATH);
    envelope.issuer_id = "verified-session".to_owned();
    *state.refresh_challenge.lock().unwrap() = Some(envelope.clone());
    Json(json!({"data":envelope}))
}

async fn renewal_refresh(
    State(state): State<Arc<RenewalFixture>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if matches!(state.mode, RefreshMode::Refuse | RefreshMode::RefuseReplay) {
        state.request_queued.notified().await;
    }
    let mut live = state.live.lock().unwrap();
    assert!(
        live.1.elapsed() < Duration::from_secs(2),
        "refresh started after expiry"
    );
    assert_refresh(&headers, &live.0);
    assert_eq!(body["binding"], json!(binding()));
    verify_signature(
        &state.refresh_challenge.lock().unwrap().take().unwrap(),
        &state.public,
        &body,
    );
    let rotations = state.refreshes.fetch_add(1, Ordering::Relaxed);
    if matches!(
        state.mode,
        RefreshMode::Refuse
            | RefreshMode::RefuseReplay
            | RefreshMode::RefuseIdle
            | RefreshMode::RefuseIdleNoCapture
    ) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let mut next = credentials("verified-session", "agent");
    next["data"]["expires_in"] = json!(2);
    *live = (next.clone(), Instant::now());
    if state.mode == RefreshMode::LoseFirstReply && rotations == 0 {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    Json(next).into_response()
}

async fn renewal_mcp(
    State(state): State<Arc<RenewalFixture>>,
    headers: HeaderMap,
    Json(request): Json<Value>,
) -> Response {
    let live = state.live.lock().unwrap();
    assert!(is_access(&headers, &live.0));
    assert!(live.1.elapsed() < Duration::from_secs(2));
    let id = &request["id"];
    if request["method"] == "tools/list" {
        return Json(json!({"jsonrpc":"2.0","id":id,"result":{"tools":[{
            "name":"fixture_write","annotations":{"readOnlyHint":false},
            "inputSchema":{"type":"object","properties":{},"additionalProperties":false}
        }]}}))
        .into_response();
    }
    assert_eq!(
        request["params"]["_meta"]["checklist/command-id"],
        json!(state.command)
    );
    assert!(request["params"]["_meta"]["checklist/command-admission"] == "fixture-proof");
    if state.attempts.fetch_add(1, Ordering::Relaxed) < 2 {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    Json(json!({"jsonrpc":"2.0","id":id,"result":{"isError":false,
        "structuredContent":{"command_id":state.command,"command_outcome":"succeeded"}
    }}))
    .into_response()
}

async fn serve_renewed_channel(
    mut machine: Machine,
    broker: UnixStream,
    state: Arc<RenewalFixture>,
) {
    let live = !matches!(
        state.mode,
        RefreshMode::Refuse | RefreshMode::RefuseReplay | RefreshMode::RefuseIdleNoCapture
    );
    let source = live.then(|| Arc::new(VerifiedMacRoot::default()));
    serve_fixture_channel(&mut machine, broker, source, move |reenroll: bool| {
        state.verifications.fetch_add(1, Ordering::Relaxed);
        let current = reenroll.then(|| credentials(MACHINE, "machine")["data"].clone());
        std::future::ready(Ok(current))
    })
    .await;
}

async fn serve_fixture_channel(
    machine: &mut Machine,
    broker: UnixStream,
    source: Option<Arc<VerifiedMacRoot>>,
    verify: impl AsyncFnMut(bool) -> std::io::Result<Option<Value>>,
) {
    serve_bound_fixture_channel(machine, broker, &binding(), source, verify).await;
}

async fn serve_bound_fixture_channel(
    machine: &mut Machine,
    broker: UnixStream,
    binding: &BrokerBinding,
    source: Option<Arc<VerifiedMacRoot>>,
    verify: impl AsyncFnMut(bool) -> std::io::Result<Option<Value>>,
) {
    use checklist_client::commands::mcp::channel::{
        ChannelOptions, SourceCapture, serve_with_workspace_and_source,
    };
    let (reader, mut writer) = broker.into_split();
    serve_with_workspace_and_source(
        machine,
        binding,
        &mut BufReader::new(reader),
        &mut writer,
        verify,
        ChannelOptions {
            verified_workspace: source.as_ref().map(|_| "/fixture/mac-workspace"),
            source: source.map(|source| source as Arc<dyn SourceCapture>),
        },
    )
    .await
    .unwrap();
}

async fn check_idle_refusal(shim: &mut BufReader<UnixStream>, state: &RenewalFixture) {
    use checklist_client::commands::mcp::channel::read_frame;

    assert_eq!(channel_frame(shim).await, json!({"ready":true}));
    let end = timeout(Duration::from_secs(5), read_frame(shim, 4096))
        .await
        .expect("terminal refusal must close the idle live-binding channel")
        .unwrap();
    assert!(end.is_none());
    assert_eq!(state.refreshes.load(Ordering::Relaxed), 1);
    assert_eq!(state.attempts.load(Ordering::Relaxed), 0);
}

async fn check_initial_unknown(shim: &mut BufReader<UnixStream>, command: Uuid) -> Value {
    assert_eq!(broker_reply(shim).await, json!({"ready":true}));
    let mut request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
        "name":"fixture_write","arguments":{}
    }});
    request["broker_deadline_ms"] = json!(deadline_ms(Duration::from_secs(5)));
    write_frame(shim, &request).await.unwrap();
    assert_unknown(&broker_reply(shim).await, command);
    request
}

async fn send_after_refresh(
    shim: &mut BufReader<UnixStream>,
    state: &RenewalFixture,
    command: Uuid,
    mut request: Value,
) -> (Value, Uuid) {
    let mode = state.mode;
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
    write_frame(shim, &request).await.unwrap();
    state.request_queued.notify_one();
    let replay = broker_reply(shim).await;
    (replay, unfamiliar)
}

fn check_refresh_result(state: &RenewalFixture, replay: &Value, unfamiliar: Uuid) {
    let data = &replay["result"]["structuredContent"];
    match state.mode {
        RefreshMode::Rotate | RefreshMode::LoseFirstReply => {
            let recovered = state.mode == RefreshMode::LoseFirstReply;
            let refreshes = state.refreshes.load(Ordering::Relaxed);
            let enrollments = state.enrollments.load(Ordering::Relaxed);
            let attempts = state.attempts.load(Ordering::Relaxed);
            assert_eq!(data["command_outcome"], "succeeded");
            assert_eq!(attempts, 3);
            assert_eq!(enrollments, 1 + usize::from(recovered));
            if recovered {
                assert_eq!(refreshes, 1);
            } else {
                assert!(refreshes >= 2);
            }
            assert!(
                state.verifications.load(Ordering::Relaxed)
                    >= refreshes + attempts + usize::from(recovered)
            );
        }
        RefreshMode::Refuse | RefreshMode::RefuseReplay => {
            check_refused_refresh(state, replay, data, unfamiliar);
        }
        RefreshMode::RefuseIdle | RefreshMode::RefuseIdleNoCapture => {
            unreachable!("idle refusal generates no reply")
        }
    }
}

fn check_refused_refresh(state: &RenewalFixture, replay: &Value, data: &Value, unfamiliar: Uuid) {
    if state.mode == RefreshMode::Refuse {
        assert_eq!(data["error"]["code"], "SESSION_REFRESH_FAILED");
        assert!(data.get("command_id").is_none());
    } else {
        assert_unknown(replay, unfamiliar);
    }
    assert_eq!(state.attempts.load(Ordering::Relaxed), 2);
    assert_eq!(state.enrollments.load(Ordering::Relaxed), 1);
}

#[derive(Default)]
struct VerifiedMacRoot(std::sync::atomic::AtomicBool);

impl checklist_client::commands::mcp::channel::SourceCapture for VerifiedMacRoot {
    fn git_capture_available(&self) -> bool {
        false
    }

    fn verify_launch(&self) -> std::io::Result<()> {
        (!self.0.load(Ordering::SeqCst))
            .then_some(())
            .ok_or_else(|| std::io::Error::other("fixture grant lost"))
    }
}

#[path = "dispatch_loss.rs"]
mod dispatch_loss;
