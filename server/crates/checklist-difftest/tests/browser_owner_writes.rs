#[path = "identity/fixtures.rs"]
pub mod fixtures;
#[path = "browser_reader/net.rs"]
pub mod net;
#[path = "browser_reader/reader.rs"]
pub mod reader;
#[path = "browser_reader/seed.rs"]
pub mod seed;

#[path = "browser_owner/http.rs"]
mod fixture_http;
#[cfg(feature = "browser-gateway-fixture")]
#[path = "browser_owner/gateway.rs"]
mod gateway;
#[path = "browser_owner/owner_web.rs"]
mod owner_web;
#[path = "browser_owner/recovery.rs"]
mod recovery;
use fixture_http::Browser;

use checklist_domain::{
    browser_selector,
    browser_write::{BrowserAction, CHALLENGE_PATH},
    identity::{BrowserCapability, Permission, encode_secret},
};
use checklist_store_runtime::identity::Credentials;
use fixtures::{Fixture, Key, OWNER_PRINCIPAL, PROJECT};
use net::{Http, body};
use reader::{LOGIN, ORIGIN, Reader};
use reqwest::{Method, RequestBuilder, StatusCode, header};
use serde_json::{Value, json};

#[path = "browser_owner/ceiling.rs"]
mod ceiling;
use ceiling::*;

const ANSWER: BrowserAction = BrowserAction::HumanRequestAnswer;
const SNOOZE: BrowserAction = BrowserAction::HumanRequestSnooze;
const CANCEL: BrowserAction = BrowserAction::HumanRequestCancel;
const MESSAGE: BrowserAction = BrowserAction::MessageSend;

#[tokio::test]
async fn disabled_switch_and_missing_capabilities_leave_no_mutations() {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    let reader = reader::enroll(&f).await;
    let before = counts(&f).await;

    let (disabled, _server) = Http::start(&f).await;
    let disabled = Browser(&disabled, &reader);
    disabled.actions(&[]).await;
    for action in BrowserAction::ALL {
        refused(
            disabled.command(action, &json!({})),
            StatusCode::FORBIDDEN,
            None,
        )
        .await;
    }

    let (enabled, _server) = Http::with_options(&f, None, true).await;
    let enabled = Browser(&enabled, &reader);
    enabled.actions(&[]).await;
    for action in BrowserAction::ALL {
        refused(
            enabled.challenge(action, &json!({}), None),
            StatusCode::FORBIDDEN,
            Some("CAPABILITY_FORBIDDEN"),
        )
        .await;
    }
    let mut scope = reader.set_scope(1);
    scope.projects[0]
        .capabilities
        .push(BrowserCapability::HumanRequestAnswer);
    f.service
        .set_browser_reader_scope(&f.operator, scope)
        .await
        .unwrap();
    enabled.actions(&[]).await;
    refused(
        enabled.challenge(ANSWER, &request_args("request"), None),
        StatusCode::FORBIDDEN,
        Some("CAPABILITY_FORBIDDEN"),
    )
    .await;
    assert_eq!(counts(&f).await, before);
}

#[tokio::test]
async fn expired_challenges_and_grants_changed_after_issue_are_refused() {
    let (f, reader, http, _server) = writer_http_fixture().await;
    let browser = Browser(&http, &reader);
    let args = request_args("answer");
    let expired = body(browser.challenge(ANSWER, &args, None)).await;
    let id: uuid::Uuid = serde_json::from_value(expired["challenge_id"].clone()).unwrap();
    sqlx::query("UPDATE checklist.auth_challenges SET expires_at=clock_timestamp() WHERE id=$1")
        .bind(id)
        .execute(&f.pool)
        .await
        .unwrap();
    refused(
        browser.signed(browser.command_with(ANSWER, &args, &expired), &expired),
        StatusCode::FORBIDDEN,
        Some("OWNER_PROOF_REFUSED"),
    )
    .await;

    let challenge = body(browser.challenge(ANSWER, &args, None)).await;
    let before = counts(&f).await;
    let mut scope = reader.set_scope(2);
    scope.projects[0].capabilities.extend([
        BrowserCapability::NeedsYouRead,
        BrowserCapability::MessageSend,
    ]);
    f.service
        .set_browser_reader_scope(&f.operator, scope)
        .await
        .unwrap();
    refused(
        browser.signed(browser.command_with(ANSWER, &args, &challenge), &challenge),
        StatusCode::FORBIDDEN,
        Some("CAPABILITY_FORBIDDEN"),
    )
    .await;
    browser.actions(&[]).await;
    assert_eq!(counts(&f).await, before);
}

#[tokio::test]
async fn private_tls_writes_record_owner_proofs_and_return_scoped_receipts() {
    let (f, agent) = seed_write_fixture().await;
    let reader = writer(&f).await;
    let (http, _server) = Http::with_options(&f, None, true).await;
    let browser = Browser(&http, &reader);
    browser.actions(&BROWSER_WRITES).await;
    check_signed_scope(&f, &browser).await;

    for (action, request, state) in [
        (SNOOZE, "snooze", "pending"),
        (CANCEL, "cancel", "canceled"),
    ] {
        let receipt = browser.submit(action, &request_args(request)).await;
        assert_eq!(receipt["result"]["state"], state);
        assert_eq!(receipt["result"]["owner_snoozed"], action == SNOOZE);
        assert_eq!(receipt["result"]["revision"], "2");
    }
    check_messages(&browser, &agent).await;
    check_records(&f, &reader).await;
    let before = counts(&f).await;
    check_forbidden_routes(&browser).await;
    assert_eq!(counts(&f).await, before);
}

async fn check_signed_scope(f: &Fixture, browser: &Browser<'_>) {
    let args = request_args("answer");
    let before = counts(f).await;
    refused(
        browser.command(ANSWER, &args),
        StatusCode::FORBIDDEN,
        Some("OWNER_PROOF_REFUSED"),
    )
    .await;
    let challenge = body(browser.challenge(ANSWER, &args, None)).await;
    check_crossed_proofs(browser, &args, &challenge).await;
    let challenge_request = |request| browser.signed(request, &challenge);
    assert_eq!(counts(f).await, (before.0 + 1, before.1, before.2));

    let done = body(challenge_request(
        browser.command_with(ANSWER, &args, &challenge),
    ))
    .await;
    assert_eq!(done["result"]["state"], "answered");
    check_challenge_retries(f, browser, &args, &challenge, &done).await;
}

async fn check_challenge_retries(
    f: &Fixture,
    browser: &Browser<'_>,
    args: &Value,
    challenge: &Value,
    done: &Value,
) {
    let after = counts(f).await;
    refused(
        browser.signed(browser.command_with(ANSWER, args, challenge), challenge),
        StatusCode::FORBIDDEN,
        None,
    )
    .await;
    assert_eq!(counts(f).await, after);
    recovery::assert_fresh_retry(f, browser, args, done).await;
}

async fn check_crossed_proofs(browser: &Browser<'_>, args: &Value, challenge: &Value) {
    let command = |origin: &str, session: &str| {
        let path = format!("{}/v1/commands/{}", browser.0.url, ANSWER.method());
        let request = browser
            .0
            .gateway
            .post(path)
            .bearer_auth(&browser.1.credentials.access_token)
            .header("x-checklist-web-user", LOGIN)
            .header("x-checklist-web-origin", origin)
            .header("x-checklist-web-session", session);
        json_post(request, command_args(args, challenge))
    };
    let challenge_request = |request| browser.signed(request, challenge);
    refused(
        challenge_request(command(ORIGIN, &encode_secret(&[8; 16]))),
        StatusCode::FORBIDDEN,
        None,
    )
    .await;
    let altered = json!({"request_id":"answer","expected_revision":1,"explanation":"changed"});
    refused(
        challenge_request(browser.command_with(ANSWER, &altered, challenge)),
        StatusCode::FORBIDDEN,
        None,
    )
    .await;
    refused(
        challenge_request(command("https://another.example", &browser.1.session)),
        StatusCode::FORBIDDEN,
        None,
    )
    .await;
}

async fn check_messages(browser: &Browser<'_>, agent: &str) {
    let note = browser
        .submit(
            MESSAGE,
            &json!({"task_id":"ticket-one","body":"Owner note","content":{
                "schema_version":1,"blocks":[{"block_id":"note","type":"markdown","fallback":"Owner note"}]
            }}),
        )
        .await;
    let direct = browser
        .submit(
            MESSAGE,
            &json!({"body":"Owner message","recipient":{"kind":"session","session_id":agent}}),
        )
        .await;
    assert_eq!(direct["result"]["delivery_status"], "queued");
    assert_eq!(
        direct["result"]["deliveries"][0]["recipient_session_id"],
        agent
    );
    assert_eq!(direct["result"]["deliveries"][0]["state"], "queued");
    let project = browser_selector::encode(PROJECT).unwrap();
    let path = format!("/v1/projects/{project}/history?task_id=ticket-one");
    let history = body(browser.read(&path)).await;
    assert!(
        history
            .to_string()
            .contains(note["result"]["message_id"].as_str().unwrap())
    );
}

async fn check_records(f: &Fixture, reader: &Reader) {
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT p.action,p.principal::text FROM checklist.owner_proofs p
         WHERE p.proof_kind='browser_authelia_session' AND p.device_id=$1 AND p.device_generation=1
         ORDER BY p.action",
    )
    .bind(&reader.credentials.issuer_id)
    .fetch_all(&f.pool)
    .await
    .unwrap();
    assert_eq!(rows.len(), 5);
    assert!(
        rows.iter()
            .all(|(_, principal)| principal == OWNER_PRINCIPAL)
    );
    let owner_verified: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.request_responses r JOIN checklist.owner_proofs p ON p.challenge_id=r.proof_id
         WHERE r.origin='owner_verified' AND p.proof_kind='browser_authelia_session'",
    ).fetch_one(&f.pool).await.unwrap();
    assert_eq!(owner_verified, 1);
    let request_states: Vec<(String,bool)> = sqlx::query_as(
        "SELECT state,owner_snoozed FROM checklist.human_requests WHERE id IN ('answer','snooze','cancel') ORDER BY id",
    ).fetch_all(&f.pool).await.unwrap();
    assert_eq!(
        request_states,
        [
            ("answered".into(), false),
            ("canceled".into(), false),
            ("pending".into(), true)
        ]
    );
}

async fn check_forbidden_routes(browser: &Browser<'_>) {
    check_media_ingress(browser).await;
    for path in [
        "/v1/commands/task_create",
        "/v1/commands/backup_create",
        "/v1/commands/project_settings_save",
        "/v1/commands/media_decide",
        "/v1/auth/owner/challenges",
        "/mcp",
    ] {
        let private = browser
            .0
            .browser_request(&browser.0.gateway, Method::POST, path, browser.1);
        refused(private, StatusCode::FORBIDDEN, None).await;
    }
    for action in BrowserAction::ALL {
        let path = format!("/v1/commands/{}", action.method());
        let published =
            browser
                .0
                .browser_request(&browser.0.native, Method::POST, &path, browser.1);
        refused(published, StatusCode::FORBIDDEN, None).await;
    }
}

async fn writer(f: &Fixture) -> Reader {
    let reader = reader::enroll(f).await;
    assert_eq!(replace_writer_scope(f, &reader, 1).await, 2);
    reader
}

async fn writer_http_fixture() -> (Fixture, Reader, Http, net::Running) {
    let (f, _) = seed_write_fixture().await;
    let reader = writer(&f).await;
    let (http, server) = Http::with_options(&f, None, true).await;
    (f, reader, http, server)
}

async fn replace_writer_scope(f: &Fixture, reader: &Reader, expected: i64) -> i64 {
    let mut scope = reader.set_scope(expected);
    scope.projects[0].capabilities.extend([
        BrowserCapability::NeedsYouRead,
        BrowserCapability::TicketDetailRead,
        BrowserCapability::AgentsRead,
        BrowserCapability::HumanRequestAnswer,
        BrowserCapability::HumanRequestSnooze,
        BrowserCapability::HumanRequestCancel,
        BrowserCapability::MessageSend,
    ]);
    let replaced = f
        .service
        .set_browser_reader_scope(&f.operator, scope)
        .await
        .unwrap();
    replaced["projects"][0]["generation"].as_i64().unwrap()
}

async fn seed_write_fixture() -> (Fixture, String) {
    let f = seed_write_data().await;
    let agent = pickup_agent(&f).await;
    (f, agent.issuer_id)
}

async fn seed_write_data() -> Fixture {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    seed::seed_tickets(&f).await;
    seed_requests(&f).await;
    f
}

async fn pickup_agent(f: &Fixture) -> Credentials {
    let key = Key::new();
    let mut approval = fixtures::machine_approval(Permission::Write);
    approval.workspaces[0]
        .capabilities
        .insert("session_inbox".into());
    let machine = f
        .enroll_approved_machine("browser-write-machine", &key, approval)
        .await;
    let mut binding = fixtures::native_binding();
    binding.capabilities.insert("session_inbox".into());
    f.agent(&key, &machine, &binding).await
}

async fn seed_requests(f: &Fixture) {
    sqlx::query(
        "INSERT INTO checklist.human_requests
          (project_id,id,revision,task_id,requester_kind,requester_label,form_revision,blocking,state,created_at,form)
         SELECT $1,id,1,'ticket-one','system','Fixture',1,false,'pending',clock_timestamp(),
                '{\"title\":\"Fixture\",\"questions\":[],\"file_requests\":[],\"blocking\":false}' FROM unnest($2::text[]) id",
    ).bind(PROJECT).bind(["answer","cancel","snooze"]).execute(&f.pool).await.unwrap();
}

async fn counts(f: &Fixture) -> (i64, i64, i64) {
    sqlx::query_as(
        "SELECT (SELECT count(*) FROM checklist.auth_challenges),
                (SELECT count(*) FROM checklist.owner_proofs),
                (SELECT count(*) FROM checklist.commands)",
    )
    .fetch_one(&f.pool)
    .await
    .unwrap()
}

fn request_args(id: &str) -> Value {
    json!({"request_id":id,"expected_revision":1,"form_revision":1})
}

fn command_args(args: &Value, challenge: &Value) -> Value {
    json!({"project_id":PROJECT,"args":args,"command_id":challenge["command_id"]})
}

fn json_post(builder: RequestBuilder, data: Value) -> RequestBuilder {
    builder
        .header(header::CONTENT_TYPE, "application/json")
        .body(data.to_string())
}

async fn refused(request: RequestBuilder, status: StatusCode, code: Option<&str>) {
    let reply = request.send().await.unwrap();
    let actual = reply.status();
    let bytes = reply.bytes().await.unwrap();
    assert_eq!(actual, status, "{}", String::from_utf8_lossy(&bytes));
    if let Some(code) = code {
        let payload: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(payload["error"]["code"], code, "{payload}");
    }
}
