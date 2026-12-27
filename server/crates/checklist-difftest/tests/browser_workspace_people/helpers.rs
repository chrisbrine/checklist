//! Shared HTTP, enrollment, header, privacy and JCS helpers for `browser_workspace_people`.

use crate::{
    fixtures::{Fixture, Key, PROJECT},
    net::Http,
    reader::{LOGIN, ORIGIN, Reader, approve_projects, pair},
};
use axum::http::{StatusCode, header};
use checklist_domain::{browser_selector, identity::encode_secret};
use checklist_store_runtime::identity::BrowserPeer;
use reqwest::{Method, Response};
use serde_json::{Value, json};

pub(crate) const ARCHIVED_PROJECT: &str = "archived-people-project";
pub(crate) const PRIVATE_PATH_MARKER: &str = "/private/secret/root/marker";
pub(crate) const PRIVATE_CONV_MARKER: &str = "priv-native-conv-marker-905";
pub(crate) const PRIVATE_EVENT_MARKER: &str = "PRIVATE_EVENT_MARKER_905";
pub(crate) const HIDDEN_PAYLOAD_MARKER: &str = "HIDDEN_PAYLOAD_SECRET_905";

pub(crate) fn selector(project_id: &str) -> String {
    browser_selector::encode(project_id).expect("valid project selector")
}

pub(crate) async fn start_people_fixture() -> (Fixture, Http, crate::net::Running) {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    crate::seed::seed_tickets(&f).await;
    crate::seed_people::seed_all(&f).await;
    let (http, running) = Http::start(&f).await;
    (f, http, running)
}

pub(crate) async fn enroll_agent_pair(f: &Fixture, seed_base: u8) -> (Reader, Reader) {
    let full = enroll_single(
        f,
        json!(["projects_read", "agents_read", "tickets_read"]),
        seed_base,
    )
    .await;
    let agents_only =
        enroll_single(f, json!(["projects_read", "agents_read"]), seed_base + 1).await;
    (full, agents_only)
}

pub(crate) async fn enroll_projects(f: &Fixture, projects: Value, seed_byte: u8) -> Reader {
    let issuer = uuid::Uuid::new_v4().to_string();
    let key = Key::new();
    let approved = approve_projects(f, &issuer, &key, projects).await;
    let session = encode_secret(&[seed_byte; 16]);
    let peer = BrowserPeer {
        login: LOGIN,
        origin: ORIGIN,
        session: &session,
    };
    Reader {
        credentials: pair(f, &approved, &issuer, &key, peer).await,
        key,
        session,
    }
}

pub(crate) async fn enroll_single(f: &Fixture, capabilities: Value, seed_byte: u8) -> Reader {
    enroll_projects(
        f,
        json!([{"project_id": PROJECT, "capabilities": capabilities}]),
        seed_byte,
    )
    .await
}

fn browser_get(http: &Http, reader: &Reader, path: &str) -> reqwest::RequestBuilder {
    http.browser_request(&http.gateway, Method::GET, path, reader)
}

pub(crate) async fn get_browser(http: &Http, reader: &Reader, path: &str) -> Response {
    browser_get(http, reader, path).send().await.unwrap()
}

pub(crate) async fn get_browser_inm(
    http: &Http,
    reader: &Reader,
    path: &str,
    etag: &str,
) -> Response {
    let conditional = browser_get(http, reader, path).header(header::IF_NONE_MATCH, etag);
    conditional.send().await.unwrap()
}

pub(crate) async fn get_owner_web(http: &Http, f: &Fixture, path: &str) -> Response {
    http.native
        .get(format!("{}/v1/owner/web{path}", http.url))
        .bearer_auth(&f.owner.access_token)
        .send()
        .await
        .unwrap()
}

pub(crate) async fn json_ok(resp: Response, label: &str) -> (Value, Option<String>) {
    assert_eq!(resp.status(), StatusCode::OK, "{label}");
    assert_eq!(resp.headers()[header::CACHE_CONTROL], "no-store", "{label}");
    assert_eq!(
        resp.headers()[header::X_CONTENT_TYPE_OPTIONS],
        "nosniff",
        "{label}"
    );
    let etag = resp
        .headers()
        .get(header::ETAG)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let raw = resp.bytes().await.unwrap();
    let body: Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(
        raw.as_ref(),
        serde_jcs::to_vec(&body).unwrap(),
        "JCS {label}"
    );
    assert_eq!(body["data"]["schema_version"], 1, "{label}");
    assert_no_private(label, &body);
    decode_reply(label, &body);
    (body, etag)
}

fn decode_reply(label: &str, body: &Value) {
    use checklist_web_core as web;
    let path = label.split_whitespace().last().unwrap();
    let target = path.split('?').next().unwrap();
    let session = target
        .strip_prefix("/v1/agents/")
        .and_then(|s| s.strip_suffix("/received"));
    let param = |name: &str| {
        path.split(['?', '&'])
            .find_map(|part| part.strip_prefix(name))
    };
    let scope = json!({
        "project_id": param("project_id=").map(|id| browser_selector::decode(id).unwrap()),
        "allowed_projects": [PROJECT, crate::fixtures::OTHER_PROJECT, ARCHIVED_PROJECT],
        "parent_id": session, "machine_id": param("machine_id="),
    })
    .to_string();
    let raw = body.to_string();
    match target {
        "/v1/agents/roster" => web::decode_agents_roster(&raw, &scope),
        "/v1/agents" => web::decode_agents(&raw, &scope),
        "/v1/workspace/activity" => web::decode_workspace_activity(&raw, &scope),
        _ => web::decode_agent_received(&raw, &scope),
    }
    .unwrap_or_else(|e| panic!("{label}: {e}"));
}

pub(crate) async fn browser_json(
    http: &Http,
    reader: &Reader,
    path: &str,
) -> (Value, Option<String>) {
    json_ok(
        get_browser(http, reader, path).await,
        &format!("browser {path}"),
    )
    .await
}

pub(crate) async fn owner_json(http: &Http, f: &Fixture, path: &str) -> (Value, Option<String>) {
    json_ok(get_owner_web(http, f, path).await, &format!("owner {path}")).await
}

pub(crate) async fn assert_status_code(
    resp: Response,
    expected: StatusCode,
    code: Option<&str>,
    label: &str,
) {
    assert_eq!(resp.status(), expected, "{label}");
    if let Some(expected_code) = code {
        let body: Value = serde_json::from_slice(&resp.bytes().await.unwrap()).unwrap();
        assert_eq!(body["error"]["code"], expected_code, "{label}: {body}");
    }
}

pub(crate) fn assert_no_private(label: &str, value: &Value) {
    let serialized = value.to_string();
    for marker in [
        PRIVATE_PATH_MARKER,
        PRIVATE_CONV_MARKER,
        PRIVATE_EVENT_MARKER,
        HIDDEN_PAYLOAD_MARKER,
    ] {
        assert!(
            !serialized.contains(marker),
            "{label} leaked {marker}: {serialized}"
        );
    }
}

pub(crate) fn find_row<'a>(rows: &'a [Value], id: &str) -> &'a Value {
    rows.iter()
        .find(|row| row["id"] == id)
        .unwrap_or_else(|| panic!("missing row id={id} in {rows:?}"))
}
