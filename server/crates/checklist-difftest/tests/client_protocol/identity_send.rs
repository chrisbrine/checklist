use super::*;
use checklist_client::commands::mcp::channel::{
    cancel_request, dispatch_acknowledgment, read_frame, read_value, serve_with_workspace,
    stamp_deadline, write_frame,
};
use checklist_domain::identity::{PROJECT_SETUP, WorkspaceSetup};
use std::sync::atomic::AtomicBool;

const WORKSPACE: &str = "/fixture/workspace";
const REFRESH: &str = "/v1/auth/token/refresh";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Route {
    Enroll,
    Setup,
    Refresh,
    Recover,
    Admission,
}

#[derive(Clone, Copy)]
enum Change {
    BindingLost,
    ShimEof,
    SetupChallengeRefused,
    SetupEnrollmentRefused,
    QueuedEof,
    CancelQueued,
    LateCancel,
    None,
}

#[tokio::test]
async fn initial_enrollment_rechecks_binding_after_the_challenge() {
    check_send(Route::Enroll, Change::BindingLost).await;
}

#[tokio::test]
async fn first_project_setup_rechecks_binding_after_the_challenge() {
    check_send(Route::Setup, Change::BindingLost).await;
}

#[tokio::test]
async fn first_project_setup_closes_on_shim_eof_during_the_challenge() {
    check_send(Route::Setup, Change::ShimEof).await;
}

#[tokio::test]
async fn first_project_setup_sends_once_with_a_current_binding() {
    check_send(Route::Setup, Change::None).await;
}

#[tokio::test]
async fn first_project_setup_closes_on_challenge_issuer_refusal() {
    check_send(Route::Setup, Change::SetupChallengeRefused).await;
}

#[tokio::test]
async fn first_project_setup_closes_on_enrollment_issuer_refusal() {
    check_send(Route::Setup, Change::SetupEnrollmentRefused).await;
}

#[tokio::test]
async fn agent_refresh_rechecks_binding_after_the_challenge() {
    check_send(Route::Refresh, Change::BindingLost).await;
}

#[tokio::test]
async fn agent_refresh_closes_on_shim_eof_during_the_challenge() {
    check_send(Route::Refresh, Change::ShimEof).await;
}

#[tokio::test]
async fn agent_refresh_closes_on_eof_after_a_queued_call() {
    check_send(Route::Refresh, Change::QueuedEof).await;
}

#[tokio::test]
async fn agent_refresh_preserves_queued_cancellation_and_the_next_call() {
    check_send(Route::Refresh, Change::CancelQueued).await;
}

#[tokio::test]
async fn agent_refresh_ignores_a_cancellation_crossing_an_earlier_reply() {
    check_send(Route::Refresh, Change::LateCancel).await;
}

#[tokio::test]
async fn uncertain_refresh_reenrollment_rechecks_binding_after_the_challenge() {
    check_send(Route::Recover, Change::BindingLost).await;
}

#[tokio::test]
async fn uncertain_refresh_reenrollment_closes_on_shim_eof_during_the_challenge() {
    check_send(Route::Recover, Change::ShimEof).await;
}

#[tokio::test]
async fn command_admission_rechecks_binding_after_catalog_lookup() {
    check_send(Route::Admission, Change::BindingLost).await;
}

struct Window {
    route: Route,
    change: Change,
    entered: Notify,
    release: Notify,
    lost: AtomicBool,
    enrolls: AtomicUsize,
    setups: AtomicUsize,
    refreshes: AtomicUsize,
    admissions: AtomicUsize,
}

impl Window {
    fn new(route: Route, change: Change) -> Self {
        Self {
            route,
            change,
            entered: Notify::new(),
            release: Notify::new(),
            lost: AtomicBool::new(false),
            enrolls: AtomicUsize::new(0),
            setups: AtomicUsize::new(0),
            refreshes: AtomicUsize::new(0),
            admissions: AtomicUsize::new(0),
        }
    }

    async fn hold_challenge(&self) {
        self.entered.notify_one();
        self.release.notified().await;
    }

    fn assert_sends(&self) {
        assert_eq!(
            self.enrolls.load(Ordering::SeqCst),
            usize::from(self.route != Route::Enroll)
        );
        assert_eq!(
            self.setups.load(Ordering::SeqCst),
            usize::from(matches!(
                self.change,
                Change::None | Change::SetupEnrollmentRefused
            ))
        );
        assert_eq!(
            self.refreshes.load(Ordering::SeqCst),
            usize::from(
                self.route == Route::Recover
                    || matches!(self.change, Change::CancelQueued | Change::LateCancel)
            )
        );
        assert_eq!(self.admissions.load(Ordering::SeqCst), 0);
    }
}

async fn check_send(route: Route, change: Change) {
    let window = Arc::new(Window::new(route, change));
    let installation = installation();
    let tls = Tls::spawn(|origin| fixture_router(origin, installation, window.clone())).await;
    let machine = resume(&tls, installation);
    let (broker, shim) = UnixStream::pair().unwrap();
    let host = serve_broker(machine, broker, window.clone());
    let shim = exercise_shim(shim, &window, change);
    let (result, ()) = timeout(Duration::from_secs(10), async { tokio::join!(host, shim) })
        .await
        .expect("identity send fixture timed out");
    result.unwrap();
    window.assert_sends();
}

pub(super) fn resume(tls: &Tls, installation: Installation) -> Machine {
    let key = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &SystemRandom::new())
        .unwrap();
    Machine::resume(
        tls.server(),
        &tls.origin,
        installation,
        Attestor::from_pkcs8(key.as_ref()).unwrap(),
        credentials(MACHINE, "machine")["data"].clone(),
    )
    .unwrap()
}

async fn serve_broker(
    mut machine: Machine,
    broker: UnixStream,
    window: Arc<Window>,
) -> std::io::Result<()> {
    let mut binding = binding();
    binding.binding_scope = "codex_cli".into();
    binding.conversation = Uuid::new_v4().to_string();
    let (reader, mut writer) = broker.into_split();
    serve_with_workspace(
        &mut machine,
        &binding,
        Some(WORKSPACE),
        &mut BufReader::new(reader),
        &mut writer,
        async |reenroll| {
            if window.lost.load(Ordering::SeqCst) {
                return Err(std::io::Error::other("fixture binding ended"));
            }
            Ok(reenroll.then(|| credentials(MACHINE, "machine")["data"].clone()))
        },
    )
    .await
}

async fn exercise_shim(shim: UnixStream, window: &Window, change: Change) {
    let mut shim = BufReader::new(shim);
    if window.route != Route::Enroll {
        assert_eq!(read_value(&mut shim).await.unwrap(), json!({"ready":true}));
    }
    if window.route == Route::Setup {
        call_setup(&mut shim).await;
    } else if window.route == Route::Admission {
        send_call(&mut shim, "fixture_write", json!({})).await;
    }
    window.entered.notified().await;
    change_during_challenge(&mut shim, window, change).await;
    window.release.notify_one();
    check_shim_reply(&mut shim, window.route, change).await;
}

async fn change_during_challenge(
    shim: &mut BufReader<UnixStream>,
    window: &Window,
    change: Change,
) {
    match change {
        Change::BindingLost => window.lost.store(true, Ordering::SeqCst),
        Change::ShimEof => shim.shutdown().await.unwrap(),
        Change::QueuedEof => {
            send_ping(shim, 1).await;
            shim.shutdown().await.unwrap();
        }
        Change::CancelQueued => {
            send_ping(shim, 1).await;
            write_frame(shim, &cancel_request(&json!(1))).await.unwrap();
        }
        Change::LateCancel => {
            write_frame(shim, &cancel_request(&json!(0))).await.unwrap();
            send_ping(shim, 1).await;
        }
        Change::None | Change::SetupChallengeRefused | Change::SetupEnrollmentRefused => (),
    }
}

async fn check_shim_reply(shim: &mut BufReader<UnixStream>, route: Route, change: Change) {
    if route == Route::Admission {
        let reply = read_value(shim).await.unwrap();
        assert_eq!(
            reply["result"]["structuredContent"]["error"]["code"],
            "NOT_AUTHORIZED"
        );
    }
    match change {
        Change::None => {
            let reply = read_value(shim).await.unwrap();
            assert_eq!(reply["result"]["structuredContent"]["connected"], true);
        }
        Change::CancelQueued => assert_cancel_and_next_ping(shim).await,
        Change::LateCancel => assert_ping(shim, 1).await,
        _ => assert!(read_frame(shim, 4096).await.unwrap().is_none()),
    }
}

async fn assert_cancel_and_next_ping(shim: &mut BufReader<UnixStream>) {
    let cancelled = read_value(shim).await.unwrap();
    assert_eq!(cancelled["id"], 1);
    assert_eq!(cancelled["error"]["code"], -32800);
    send_ping(shim, 2).await;
    assert_ping(shim, 2).await;
}

async fn assert_ping(shim: &mut BufReader<UnixStream>, id: u32) {
    assert_eq!(
        read_value(shim).await.unwrap(),
        json!({"jsonrpc":"2.0","id":id,"result":{}})
    );
}

async fn send_ping(shim: &mut BufReader<UnixStream>, id: u32) {
    let mut request = json!({"jsonrpc":"2.0","id":id,"method":"ping"});
    stamp_deadline(
        &mut request,
        tokio::time::Instant::now() + Duration::from_secs(7),
    )
    .unwrap();
    write_frame(shim, &request).await.unwrap();
}

async fn call_setup(shim: &mut BufReader<UnixStream>) {
    let command = Uuid::new_v4();
    send_call(
        shim,
        "project_create",
        json!({"command_id":command,"name":"Fixture"}),
    )
    .await;
    assert_eq!(
        read_value(shim).await.unwrap(),
        json!({"id":1,"dispatch_command_id":command})
    );
    write_frame(shim, &dispatch_acknowledgment(&json!(1), Some(command)))
        .await
        .unwrap();
}

async fn send_call(shim: &mut BufReader<UnixStream>, name: &str, arguments: Value) {
    let mut request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
        "name":name,"arguments":arguments
    }});
    stamp_deadline(
        &mut request,
        tokio::time::Instant::now() + Duration::from_secs(7),
    )
    .unwrap();
    write_frame(shim, &request).await.unwrap();
}

fn fixture_router(origin: &str, installation: Installation, window: Arc<Window>) -> Router {
    Router::new()
        .route("/v1/auth/agents/challenge", post(agent_challenge_handler))
        .route("/v1/auth/token/challenge", post(refresh_challenge_handler))
        .with_state((origin.to_owned(), installation, window.clone()))
        .route(AGENT_PATH, post(enroll_handler))
        .route(REFRESH, post(refresh_handler))
        .route("/mcp", post(catalog_handler))
        .route("/v1/command-admissions", post(admission_handler))
        .with_state(window)
}

async fn agent_challenge_handler(
    State((origin, installation, window)): State<(String, Installation, Arc<Window>)>,
    Json(body): Json<Value>,
) -> axum::response::Response {
    let mut envelope = challenge(installation, &origin, "agent_enroll", AGENT_PATH);
    let setup = body.get("setup");
    let mut executing_setup = false;
    if let Some(setup) = setup {
        let setup: WorkspaceSetup = serde_json::from_value(setup.clone()).unwrap();
        let arguments = body.get("arguments").filter(|value| !value.is_null());
        envelope.purpose = PROJECT_SETUP.into();
        envelope.payload_sha256 = setup.digest(arguments).unwrap();
        if let Some(arguments) = arguments {
            envelope.command_id = serde_json::from_value(arguments["command_id"].clone()).unwrap();
            executing_setup = true;
        }
    } else if window.route == Route::Enroll
        || (window.route == Route::Recover && window.enrolls.load(Ordering::SeqCst) == 1)
    {
        window.hold_challenge().await;
    }
    if executing_setup {
        window.hold_challenge().await;
        if matches!(window.change, Change::SetupChallengeRefused) {
            return StatusCode::UNAUTHORIZED.into_response();
        }
    }
    Json(json!({"data":envelope})).into_response()
}

async fn refresh_challenge_handler(
    State((origin, installation, window)): State<(String, Installation, Arc<Window>)>,
) -> Json<Value> {
    let mut envelope = challenge(installation, &origin, "token_refresh", REFRESH);
    envelope.issuer_id = "verified-session".into();
    if window.route == Route::Refresh {
        window.hold_challenge().await;
    }
    Json(json!({"data":envelope}))
}

async fn enroll_handler(
    State(window): State<Arc<Window>>,
    Json(body): Json<Value>,
) -> axum::response::Response {
    let mut issued = credentials("verified-session", "agent");
    issued["data"]["expires_in"] = json!(2);
    if body.get("setup").is_some() {
        window.setups.fetch_add(1, Ordering::SeqCst);
        if matches!(window.change, Change::SetupEnrollmentRefused) {
            return StatusCode::UNAUTHORIZED.into_response();
        }
        return Json(json!({"data":{"project":{"name":"Fixture"},"credentials":issued["data"]}}))
            .into_response();
    }
    window.enrolls.fetch_add(1, Ordering::SeqCst);
    if window.route == Route::Setup {
        return StatusCode::FORBIDDEN.into_response();
    }
    Json(issued).into_response()
}

async fn refresh_handler(State(window): State<Arc<Window>>) -> axum::response::Response {
    window.refreshes.fetch_add(1, Ordering::SeqCst);
    if matches!(window.change, Change::CancelQueued | Change::LateCancel) {
        return Json(credentials("verified-session", "agent")).into_response();
    }
    StatusCode::SERVICE_UNAVAILABLE.into_response()
}

async fn catalog_handler(
    State(window): State<Arc<Window>>,
    Json(body): Json<Value>,
) -> Json<Value> {
    if body["method"] == "ping" {
        return Json(json!({"jsonrpc":"2.0","id":body["id"],"result":{}}));
    }
    assert_eq!(body["method"], "tools/list");
    window.hold_challenge().await;
    Json(json!({"jsonrpc":"2.0","id":body["id"],"result":{"tools":[{
        "name":"fixture_write","inputSchema":{"type":"object"}
    }]}}))
}

async fn admission_handler(State(window): State<Arc<Window>>) -> StatusCode {
    window.admissions.fetch_add(1, Ordering::SeqCst);
    StatusCode::SERVICE_UNAVAILABLE
}
