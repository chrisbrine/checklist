//! Run the private broker binary against the assembled HTTPS registry.
//! The host effects and the provider event connections are recorded fixtures.

#[path = "../scenario_support/desktop_broker.rs"]
mod desktop_broker;
use desktop_broker::{Broker, Connection, Frames, registration};

use super::{Case, DesktopProvider, TASK, active_claim, delivery, projection, receipt};
use crate::identity_fixture::{Fixture, Key, PROJECT, RECOVERY_TEST_KEY, sign_command};
use axum::{
    Json,
    http::Extensions,
    response::{IntoResponse, Response},
};
use axum_server::tls_rustls::RustlsConfig;
use checklist_api_registry::registry::{Config, Registry};
use checklist_client::commands::mcp::channel::{
    dispatch_acknowledgment, dispatched_command, stamp_deadline,
};
use checklist_domain::identity::{BrokerBinding, Origin};
use checklist_store_native_service::desktop_observations::Target;
use checklist_store_runtime::identity::IdentityService;
use checklist_store_runtime::native_handoff::{PREPARE, START};
use futures_util::future::{Either, select};
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair};
use ring::{
    rand::SystemRandom,
    signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair},
};
use serde_json::{Value, json};
use std::{
    net::TcpListener,
    os::{
        fd::AsRawFd,
        linux::net::SocketAddrExt,
        unix::net::{SocketAddr, UnixListener, UnixStream as StdStream},
    },
    pin::pin,
    sync::{Arc, OnceLock},
    time::Duration,
};
use tokio::{
    io::AsyncWriteExt,
    sync::{OwnedSemaphorePermit, Semaphore, watch},
    task::JoinHandle,
    time::Instant,
};
use uuid::Uuid;

const REPORT: &str = "codex_handoff_report";

struct Service {
    origin: String,
    ca: String,
    task: JoinHandle<()>,
}

impl Drop for Service {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Service {
    async fn start(fixture: &Fixture) -> Self {
        let socket = TcpListener::bind("127.0.0.1:0").unwrap();
        socket.set_nonblocking(true).unwrap();
        let origin = format!("https://{}", socket.local_addr().unwrap());
        let mut ca = CertificateParams::default();
        ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let ca = CertifiedIssuer::self_signed(ca, KeyPair::generate().unwrap()).unwrap();
        let key = KeyPair::generate().unwrap();
        let certificate = CertificateParams::new(vec!["127.0.0.1".into()])
            .unwrap()
            .signed_by(&key, &ca)
            .unwrap();
        let tls = RustlsConfig::from_pem(
            certificate.pem().into_bytes(),
            key.serialize_pem().into_bytes(),
        )
        .await
        .unwrap();
        let origin_binding = Origin::parse(&origin).unwrap();
        let (identity, _) = IdentityService::new(
            fixture.store.clone(),
            origin_binding.clone(),
            RECOVERY_TEST_KEY,
            1,
        )
        .unwrap();
        let config = Config {
            pool: fixture.pool.clone(),
            store: fixture.store.clone(),
            identity: Arc::new(identity),
            verifier: *RECOVERY_TEST_KEY,
            cursor_key: [18; 32],
            key_version: 1,
            origin: origin_binding,
            transfer_origin: None,
            objects: None,
        };
        let (_wake, events) = watch::channel(());
        let routes = Registry::new(config, events, projection, raw_response, reserve).routers();
        let app = routes.ordinary.merge(routes.mcp);
        let task = tokio::spawn(async move {
            axum_server::from_tcp_rustls(socket, tls)
                .unwrap()
                .serve(app.into_make_service())
                .await
                .unwrap();
        });
        Self {
            origin,
            ca: ca.pem(),
            task,
        }
    }
}

fn raw_response(_: &Extensions, raw: String) -> Response {
    Json(serde_json::from_str::<Value>(&raw).unwrap()).into_response()
}

fn reserve(_: &Extensions, size: usize) -> Option<OwnedSemaphorePermit> {
    static BUDGET: OnceLock<Arc<Semaphore>> = OnceLock::new();
    BUDGET
        .get_or_init(|| Arc::new(Semaphore::new(16 * 1024 * 1024)))
        .clone()
        .try_acquire_many_owned(u32::try_from(size).ok()?)
        .ok()
}

fn connection<'a>(service: &'a Service, case: &Case) -> Connection<'a> {
    Connection {
        origin: &service.origin,
        ca: &service.ca,
        identity: case.fixture.store.identity(),
    }
}

async fn setup(provider: DesktopProvider) -> (Case, Service, Vec<u8>) {
    let pkcs8 =
        EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &SystemRandom::new())
            .unwrap()
            .as_ref()
            .to_vec();
    let case = Case::with_binding(provider, true, true, Key::from_pkcs8(&pkcs8), |binding| {
        binding.native_installation = "fixture-native-mac-broker".into();
        if provider == DesktopProvider::Codex {
            binding
                .capabilities
                .extend([START.into(), REPORT.into(), "task_get".into()]);
        }
    })
    .await;
    let service = Service::start(&case.fixture).await;
    (case, service, pkcs8)
}

#[checklist_test_pg::pg_test]
async fn codex_dispatch_claims_an_eligible_note_and_shared_closure_stays_unknown() {
    let (case, service, key) = setup(DesktopProvider::Codex).await;
    let action = registration(
        &case.target,
        &case.binding,
        json!({"provider":"fixture_codex"}),
    );
    let mut broker = Broker::spawn(
        connection(&service, &case),
        &case.machine,
        &key,
        action,
        &[],
    )
    .await;
    assert_eq!(broker.control.receive().await["ready"], true);
    assert_eq!(
        broker.control(json!({"kind":"dispatch"})).await["dispatch"],
        "no_job"
    );
    let note = case.note(false).await;
    assert_eq!(
        broker.control(json!({"kind":"dispatch"})).await["dispatch"],
        "accepted"
    );
    assert_eq!(
        case.delivery_state(delivery(&note)).await,
        ("queued".into(), Some("provider_accepted".into()), false)
    );

    active_claim(&case, "codex_desktop").await;
    assert_eq!(
        broker.control(json!({"kind":"lifecycle"})).await["state"],
        "unknown"
    );
    super::assert_claim_still_active(&case).await;
    broker.finish().await;
}

#[checklist_test_pg::pg_test]
async fn claude_dispatch_receives_callback_and_closure_releases_claim() {
    let (case, service, key) = setup(DesktopProvider::Claude).await;
    let address = SocketAddr::from_abstract_name(Uuid::new_v4().simple().to_string()).unwrap();
    let listener = UnixListener::bind_addr(&address).unwrap();
    let fd = listener.as_raw_fd();
    let action = registration(
        &case.target,
        &case.binding,
        json!({"provider":"fixture_claude","listener_fd":fd}),
    );
    let mut broker = Broker::spawn(
        connection(&service, &case),
        &case.machine,
        &key,
        action,
        &[fd],
    )
    .await;
    assert_eq!(broker.control.receive().await["ready"], true);
    let note = case.note(true).await;
    assert_eq!(
        broker.control(json!({"kind":"dispatch"})).await["dispatch"],
        "transport_written"
    );

    let mut callback = Frames::new(StdStream::connect_addr(&address).unwrap());
    callback
        .send(&json!({"type":"control","action":"peer_message_status",
        "orig_msg_id":note["id"],"status":"held"}))
        .await;
    // EOF is emitted when the broker has finished the bounded callback handler.
    callback.expect_eof().await;
    let inbox = case.inbox().await;
    let held = inbox["deliveries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == *delivery(&note))
        .unwrap();
    assert_eq!(held["host_status"], "held");
    assert!(!case.delivery_state(delivery(&note)).await.2);

    active_claim(&case, "claude_desktop").await;
    let closure = broker.control(json!({"kind":"lifecycle"})).await;
    assert_eq!(closure["state"], "ended");
    assert_eq!(closure["released_attempt_ids"], json!(["fixture-attempt"]));
    broker.finish().await;
}

async fn qualify(provider: &mut Frames, accept: bool) -> Value {
    let mut probe = provider.receive().await;
    assert_eq!(probe["kind"], "qualify");
    assert_eq!(probe["tool"], "codex_app.create_thread");
    let scope = probe["scope"].clone();
    probe["kind"] = json!("qualified");
    if !accept {
        probe["tool"] = json!("fixture.wrong_operation");
    }
    provider.send(&probe).await;
    scope
}

async fn start_from_shim(
    service: &Service,
    case: &Case,
    key: &[u8],
    valid: bool,
) -> (Target, BrokerBinding, Value) {
    let mut binding = case.binding.clone();
    binding.conversation = Uuid::new_v4().to_string();
    let (shim, worker) = StdStream::pair().unwrap();
    let (provider, events) = StdStream::pair().unwrap();
    let mut shim = Frames::new(shim);
    let mut provider = Frames::new(provider);
    let uid = shim.0.get_ref().peer_cred().unwrap().uid();
    let action = json!({"kind":"serve","channel_fd":worker.as_raw_fd(),"peer_uid":uid,
        "peer_pid":std::process::id(),"binding":binding,
        "handoff":{"kind":"fixture","fd":events.as_raw_fd()},
    });
    let mut broker = Broker::spawn(
        connection(service, case),
        &case.machine,
        key,
        action,
        &[worker.as_raw_fd(), events.as_raw_fd()],
    )
    .await;
    shim.send(&json!({"origin":service.origin})).await;
    qualify(&mut provider, valid).await;
    let response = request_start(&mut shim, &mut broker.control, &binding).await;
    assert_eq!(response["result"]["isError"], false, "{response}");
    let target = target_for(case, &binding).await;
    shim.0.get_mut().shutdown().await.unwrap();
    broker.finish().await;
    (
        target,
        binding,
        response["result"]["structuredContent"]["data"].clone(),
    )
}

async fn request_start(shim: &mut Frames, control: &mut Frames, binding: &BrokerBinding) -> Value {
    assert_eq!(
        receive_verified(shim, control, binding).await,
        json!({"ready":true})
    );
    let mut request = json!({"id":1,"jsonrpc":"2.0","method":"tools/call",
        "params":{"name":START,"arguments":{"project_id":PROJECT,"task_id":TASK}}});
    stamp_deadline(&mut request, Instant::now() + Duration::from_secs(20)).unwrap();
    shim.send(&request).await;
    let notice = receive_verified(shim, control, binding).await;
    let command = dispatched_command(&notice, &json!(1))
        .unwrap()
        .flatten()
        .unwrap_or_else(|| panic!("expected durable start dispatch, received {notice}"));
    shim.send(&dispatch_acknowledgment(&json!(1), Some(command)))
        .await;
    receive_verified(shim, control, binding).await
}

async fn receive_verified(
    shim: &mut Frames,
    control: &mut Frames,
    binding: &BrokerBinding,
) -> Value {
    let mut reply = pin!(shim.receive());
    loop {
        let request = match select(reply.as_mut(), pin!(control.receive())).await {
            Either::Left((response, _)) => return response,
            Either::Right((request, _)) => request,
        };
        assert_eq!(request, json!({"verify_binding":true,"reenroll":false}));
        control.send(&json!({"verified_binding":binding})).await;
    }
}

async fn target_for(case: &Case, binding: &BrokerBinding) -> Target {
    // Read only the nonsecret canonical target minted by the assembled enrollment.
    let (session_id, generation) = sqlx::query_as(
        "SELECT id::text,authorization_generation::bigint FROM checklist.sessions
         WHERE native_installation=$1 AND native_conversation_id=$2",
    )
    .bind(&binding.native_installation)
    .bind(&binding.conversation)
    .fetch_one(&case.fixture.pool)
    .await
    .unwrap();
    Target {
        project_id: PROJECT.into(),
        session_id,
        recipient_generation: generation,
        installation: binding.native_installation.clone(),
        conversation: binding.conversation.parse().unwrap(),
        provider: DesktopProvider::Codex,
    }
}

async fn handoff_broker(
    service: &Service,
    case: &Case,
    key: &[u8],
    target: &Target,
    binding: &BrokerBinding,
) -> (Broker, Frames, Value) {
    let (provider, events) = StdStream::pair().unwrap();
    let mut provider = Frames::new(provider);
    let fd = events.as_raw_fd();
    let action = registration(
        target,
        binding,
        json!({"provider":"fixture_codex","handoff":{"kind":"fixture","fd":fd}}),
    );
    let mut broker =
        Broker::spawn(connection(service, case), &case.machine, key, action, &[fd]).await;
    let scope = qualify(&mut provider, true).await;
    assert_eq!(
        broker.control.receive().await,
        json!({"ready":true,"handoff_qualified":true})
    );
    (broker, provider, scope)
}

async fn report(
    broker: &mut Broker,
    provider: &mut Frames,
    scope: &Value,
    expected: &Value,
    event: Value,
) -> Value {
    provider.send(&json!({
        "protocol":"checklist.codex_handoff.v1","scope":scope,"project_id":PROJECT,"event":event,
    })).await;
    broker
        .control(json!({"kind":"handoff","expected":expected}))
        .await
}

#[checklist_test_pg::pg_test]
async fn only_qualified_create_reply_for_the_exact_invocation_settles_the_start() {
    let (case, service, key) = setup(DesktopProvider::Codex).await;
    let (target, binding, start) = start_from_shim(&service, &case, &key, true).await;
    assert_eq!(start["state"], "prepared");
    let (mut broker, mut provider, scope) =
        handoff_broker(&service, &case, &key, &target, &binding).await;
    let request = Uuid::new_v4();
    let thread = Uuid::new_v4();
    let expected = json!({"kind":"start","task_id":TASK,"attempt_id":start["attempt_id"],"request_id":request});
    let actual = json!({"kind":"create_reply","tool":"codex_app.create_thread","task_id":TASK,
        "attempt_id":start["attempt_id"],"request_id":request,"outcome":{"state":"created","thread_id":thread}});
    let mut wrong_scope = scope.clone();
    wrong_scope["workspace_id"] = json!("unrelated-fixture-root");
    assert_eq!(
        report(
            &mut broker,
            &mut provider,
            &wrong_scope,
            &expected,
            actual.clone()
        )
        .await,
        json!({"published":false})
    );
    let mut wrong_request = actual.clone();
    wrong_request["request_id"] = json!(Uuid::new_v4());
    assert_eq!(
        report(&mut broker, &mut provider, &scope, &expected, wrong_request).await,
        json!({"published":false})
    );
    let mut malformed = actual.clone();
    malformed["outcome"]["thread_id"] = Value::Null;
    assert_eq!(
        report(&mut broker, &mut provider, &scope, &expected, malformed).await,
        json!({"published":false})
    );
    let published = report(&mut broker, &mut provider, &scope, &expected, actual).await;
    assert_eq!(published["data"]["state"], "host_created", "{published}");
    assert_eq!(published["data"]["thread_id"], json!(thread));
    broker.finish().await;
}

#[checklist_test_pg::pg_test]
async fn unqualified_create_has_fallback_and_only_correlated_owner_input_marks_send() {
    let (case, service, key) = setup(DesktopProvider::Codex).await;
    let (_, binding, fallback) = start_from_shim(&service, &case, &key, false).await;
    assert_eq!(fallback["state"], "unavailable");
    assert!(fallback.get("host_request").is_none());
    let args = json!({"task_id":TASK,"expected_revision":1,"provider":"codex","attempt_id":fallback["attempt_id"]});
    let signed = sign_command(&case.fixture, PREPARE, Some(PROJECT), &args).await;
    let prepared = checklist_api::native_handoff::submit(
        &case.fixture.service,
        &case.fixture.owner.access_token,
        PROJECT,
        PREPARE,
        &args,
        signed.mutation(),
    )
    .await
    .unwrap();
    let preparation = prepared.command_id.clone();
    assert_eq!(receipt(prepared)["owner_send_required"], true);

    let mut new_binding = binding;
    new_binding.conversation = Uuid::new_v4().to_string();
    let _enrolled = case
        .fixture
        .agent(&Key::from_pkcs8(&key), &case.machine, &new_binding)
        .await;
    let target = target_for(&case, &new_binding).await;
    let (mut broker, mut provider, scope) =
        handoff_broker(&service, &case, &key, &target, &new_binding).await;
    let expected = json!({"kind":"owner_send","task_id":TASK,"preparation_id":preparation});
    let event = json!({"kind":"owner_send","task_id":TASK,"preparation_id":preparation,
        "thread_id":target.conversation});
    for (field, replacement) in [
        ("kind", json!("composer_opened")),
        ("preparation_id", json!(Uuid::new_v4())),
        ("thread_id", json!(Uuid::new_v4())),
    ] {
        let mut unrelated = event.clone();
        unrelated[field] = replacement;
        assert_eq!(
            report(&mut broker, &mut provider, &scope, &expected, unrelated).await,
            json!({"published":false})
        );
    }
    let published = report(&mut broker, &mut provider, &scope, &expected, event.clone()).await;
    assert_eq!(published["data"]["state"], "sent", "{published}");
    assert_eq!(published["data"]["thread_id"], json!(target.conversation));
    let replay = report(&mut broker, &mut provider, &scope, &expected, event).await;
    assert_eq!(
        published["data"]["receipt_id"],
        replay["data"]["receipt_id"]
    );
    broker.finish().await;
}
