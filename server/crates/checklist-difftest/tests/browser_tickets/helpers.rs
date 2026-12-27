use super::fixtures::{Fixture, Key, PROJECT, sign_command};
use super::m2_seed;
use super::net::{Http, Running, body};
use super::reader::{self, LOGIN, ORIGIN, Reader, approve_projects, pair};
use super::seed;
use axum::http::{StatusCode, header};
use checklist_domain::{browser_selector, identity::encode_secret};
use checklist_store_events::{EventDraft, finish_transaction};
use checklist_store_runtime::identity::BrowserPeer;
use reqwest::Method;
use serde_json::{Value, json};
use uuid::Uuid;

pub(crate) struct TestEnv {
    pub(crate) f: Fixture,
    pub(crate) reader: Reader,
    pub(crate) http: Http,
    pub(crate) _running: Running,
    pub(crate) sel: String,
}

pub(crate) async fn setup_seeded() -> Fixture {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    seed::seed_tickets(&f).await;
    m2_seed::seed(&f).await;
    f
}

pub(crate) async fn start_env(f: Fixture) -> TestEnv {
    let reader = reader::enroll_all(&f).await;
    let (http, _running) = Http::start(&f).await;
    let sel = browser_selector::encode(PROJECT).unwrap();
    TestEnv {
        f,
        reader,
        http,
        _running,
        sel,
    }
}

pub(crate) async fn get_browser(http: &Http, reader: &Reader, path: &str) -> Value {
    body(http.browser_request(&http.gateway, Method::GET, path, reader)).await
}

pub(crate) async fn get_owner_web(http: &Http, f: &Fixture, path: &str) -> Value {
    body(
        http.native
            .get(format!("{}/v1/owner/web{path}", http.url))
            .bearer_auth(&f.owner.access_token),
    )
    .await
}

pub(crate) async fn assert_parity(http: &Http, f: &Fixture, reader: &Reader, path: &str) -> Value {
    let browser = get_browser(http, reader, path).await;
    let owner = get_owner_web(http, f, path).await;
    assert_eq!(
        normalize_as_of(&browser),
        normalize_as_of(&owner),
        "browser vs /v1/owner/web parity mismatch on {path}"
    );
    browser
}

fn normalize_as_of(value: &Value) -> Value {
    let mut copy = value.clone();
    if let Some(step) = copy.pointer_mut("/data/item/step")
        && step.get("as_of").is_some()
    {
        step["as_of"] = json!("NORMALIZED");
    }
    copy
}

pub(crate) async fn get_with_etag(
    http: &Http,
    reader: &Reader,
    path: &str,
    etag: Option<&str>,
) -> (StatusCode, Option<String>, Option<Value>) {
    let mut req = http.browser_request(&http.gateway, Method::GET, path, reader);
    if let Some(tag) = etag {
        req = req.header(header::IF_NONE_MATCH, tag);
    }
    let res = req.send().await.unwrap();
    let status = res.status();
    let out_etag = res
        .headers()
        .get(header::ETAG)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let raw = res.bytes().await.unwrap();
    let parsed = (!raw.is_empty()).then(|| serde_json::from_slice(&raw).unwrap());
    (status, out_etag, parsed)
}

pub(crate) async fn enroll_scope(f: &Fixture, scope: Value) -> Reader {
    let issuer = Uuid::new_v4().to_string();
    let key = Key::new();
    let session = encode_secret(&[29; 16]);
    let approved = approve_projects(f, &issuer, &key, scope).await;
    let peer = BrowserPeer {
        login: LOGIN,
        origin: ORIGIN,
        session: &session,
    };
    let credentials = pair(f, &approved, &issuer, &key, peer).await;
    Reader {
        credentials,
        key,
        session,
    }
}

fn command_router(f: &Fixture) -> axum::Router {
    use axum::{Json, http::HeaderValue, response::IntoResponse};
    use checklist_api_registry::registry::{Config, Registry};

    let config = Config {
        pool: f.pool.clone(),
        store: f.store.clone(),
        identity: f.service.clone(),
        verifier: *super::fixtures::RECOVERY_TEST_KEY,
        cursor_key: [73; 32],
        key_version: 1,
        origin: checklist_domain::identity::Origin::parse("https://identity.example").unwrap(),
        transfer_origin: None,
        objects: None,
    };
    let (_, wakes) = tokio::sync::watch::channel(());
    Registry::new(
        config,
        wakes,
        |_, value| Json(value).into_response(),
        |_, raw| {
            let mut res = raw.to_owned().into_response();
            res.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            );
            res
        },
        |_, _| None,
    )
    .routers()
    .ordinary
}

pub(crate) async fn owner_command(
    f: &Fixture,
    method: &str,
    project: &str,
    args: &Value,
) -> (StatusCode, Value) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = command_router(f);
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let mut wire = args.clone();
    wire["project_id"] = json!(project);
    let signed = sign_command(f, method, Some(project), args).await;
    let mutation = signed.mutation();
    let res = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .post(format!("http://{addr}/v1/commands/{method}"))
        .bearer_auth(&f.owner.access_token)
        .header("checklist-command-id", mutation.command_id)
        .header("checklist-command-admission", mutation.admission.unwrap())
        .header("checklist-device-id", &signed.headers.device_id)
        .header(
            "checklist-challenge-id",
            signed.headers.challenge_id.to_string(),
        )
        .header(
            "checklist-signature",
            encode_secret(signed.headers.signature.as_bytes()),
        )
        .header("content-type", "application/json")
        .body(serde_json::to_vec(&wire).unwrap())
        .send()
        .await
        .unwrap();
    let status = res.status();
    let bytes = res.bytes().await.unwrap();
    server.abort();
    let payload: Value = serde_json::from_slice(&bytes).unwrap();
    (status, payload)
}

pub(crate) async fn emit_event(
    f: &Fixture,
    project: &str,
    family: &str,
    entity_id: &str,
    visibility: &str,
) {
    let draft = EventDraft {
        id: Uuid::new_v4(),
        project_id: Some(project.to_owned()),
        actor: "fixture".into(),
        kind: format!("{family}_updated"),
        entity_kind: Some(family.to_owned()),
        entity_id: Some(entity_id.to_owned()),
        entity_revision: Some(2),
        visibility: visibility.to_owned(),
        visibility_key: None,
        owner_proof_id: None,
        payload: json!({}),
    };
    finish_transaction(f.pool.begin().await.unwrap(), vec![draft], false)
        .await
        .unwrap();
}

pub(crate) async fn replay_sse(http: &Http, reader: &Reader, cursor: &str) -> Vec<Value> {
    let mut stream = http
        .browser_request(&http.gateway, Method::GET, "/v1/events", reader)
        .header("Last-Event-ID", cursor)
        .send()
        .await
        .unwrap();
    assert_eq!(stream.status(), StatusCode::OK);
    let mut buf = String::new();
    while !buf.contains("event: ready\n") {
        let chunk = stream.chunk().await.unwrap().unwrap();
        buf.push_str(std::str::from_utf8(&chunk).unwrap());
    }
    buf.split("\n\n")
        .filter(|frame| frame.starts_with("event: change\n"))
        .map(|frame| {
            let line = frame
                .lines()
                .find_map(|l| l.strip_prefix("data: "))
                .unwrap();
            serde_json::from_str(line).unwrap()
        })
        .collect()
}

pub(crate) fn encode_filter(view: &Value) -> String {
    let raw = serde_json::to_vec(&json!({"view": view})).unwrap();
    encode_secret(&raw)
}
