//! Shared HTTP, enrollment, validator, and privacy helpers for `browser_ticket_records` (CL-921).

use crate::{
    fixtures::{Fixture, Key, PROJECT},
    net::{Http, Running},
    reader::{self, LOGIN, ORIGIN, Reader, approve_projects, pair},
    seed_records,
};
use axum::http::{StatusCode, header};
use checklist_domain::{browser_selector, identity::encode_secret};
use checklist_store_runtime::identity::BrowserPeer;
use reqwest::{Method, Response};
use serde_json::{Value, json};

pub(crate) const PRIVATE_MARKER: &str = "PRIVATE_MARKER";
pub(crate) const AGENT_LABEL_MARKER: &str = "SecretAgentLabel-921";

pub(crate) struct SeededEnv {
    pub(crate) f: Fixture,
    pub(crate) full: Reader,
    pub(crate) http: Http,
    pub(crate) _running: Running,
    pub(crate) sel: String,
}

pub(crate) async fn start_seeded_env() -> SeededEnv {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    seed_records::seed_full(&f).await;
    let full = reader::enroll_all(&f).await;
    let (http, _running) = Http::start(&f).await;
    let sel = browser_selector::encode(PROJECT).unwrap();
    SeededEnv {
        f,
        full,
        http,
        _running,
        sel,
    }
}

pub(crate) fn all_eleven_paths(sel: &str, ticket: &str) -> [String; 11] {
    [
        format!("/v1/projects/{sel}/triages/triage/stays"),
        format!("/v1/projects/{sel}/triages/triage/batches"),
        format!("/v1/projects/{sel}/batches/batch-1"),
        format!("/v1/projects/{sel}/tickets/{ticket}/requests"),
        format!("/v1/projects/{sel}/tickets/{ticket}/health"),
        format!("/v1/projects/{sel}/tickets/{ticket}/earlier-files"),
        format!("/v1/projects/{sel}/tickets/{ticket}/sources"),
        format!("/v1/projects/{sel}/tickets/{ticket}/submissions"),
        format!("/v1/projects/{sel}/tickets/{ticket}/submissions/manifest"),
        format!("/v1/projects/{sel}/messages/owner-note"),
        format!("/v1/projects/{sel}/messages/owner-note/deliveries"),
    ]
}

pub(crate) async fn enroll_caps(f: &Fixture, capabilities: Value) -> Reader {
    let issuer = uuid::Uuid::new_v4().to_string();
    let key = Key::new();
    let session = encode_secret(&[44; 16]);
    let scope = json!([{"project_id": PROJECT, "capabilities": capabilities}]);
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

pub(crate) async fn get_browser(http: &Http, reader: &Reader, path: &str) -> Response {
    http.browser_request(&http.gateway, Method::GET, path, reader)
        .send()
        .await
        .unwrap()
}

pub(crate) async fn get_browser_inm(
    http: &Http,
    reader: &Reader,
    path: &str,
    etag: &str,
) -> Response {
    http.browser_request(&http.gateway, Method::GET, path, reader)
        .header(header::IF_NONE_MATCH, etag)
        .send()
        .await
        .unwrap()
}

pub(crate) async fn get_owner_web(http: &Http, f: &Fixture, path: &str) -> Response {
    http.native
        .get(format!("{}/v1/owner/web{path}", http.url))
        .bearer_auth(&f.owner.access_token)
        .send()
        .await
        .unwrap()
}

pub(crate) async fn get_json_browser(
    http: &Http,
    reader: &Reader,
    path: &str,
) -> (Value, Option<String>) {
    let resp = get_browser(http, reader, path).await;
    assert_eq!(resp.status(), StatusCode::OK, "browser GET {path}");
    let etag = resp
        .headers()
        .get(header::ETAG)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let body: Value = serde_json::from_slice(&resp.bytes().await.unwrap()).unwrap();
    assert_eq!(body["data"]["schema_version"], 1, "{path}");
    assert_no_private(path, &body);
    (body, etag)
}

pub(crate) async fn get_json_owner(http: &Http, f: &Fixture, path: &str) -> Value {
    let resp = get_owner_web(http, f, path).await;
    assert_eq!(resp.status(), StatusCode::OK, "owner web GET {path}");
    let body: Value = serde_json::from_slice(&resp.bytes().await.unwrap()).unwrap();
    assert_eq!(body["data"]["schema_version"], 1, "owner {path}");
    assert_no_private(path, &body);
    body
}

pub(crate) fn assert_no_private(label: &str, value: &Value) {
    let serialized = value.to_string();
    assert!(
        !serialized.contains(PRIVATE_MARKER),
        "{label} leaked {PRIVATE_MARKER}: {serialized}"
    );
}

pub(crate) async fn assert_cacheable_roundtrip(http: &Http, reader: &Reader, path: &str) {
    let (_, etag) = get_json_browser(http, reader, path).await;
    let tag = etag.unwrap_or_else(|| panic!("expected ETag on cacheable {path}"));
    let hit = get_browser_inm(http, reader, path, &tag).await;
    assert_eq!(hit.status(), StatusCode::NOT_MODIFIED, "304 miss on {path}");
    assert_eq!(
        hit.headers()
            .get(header::ETAG)
            .and_then(|v| v.to_str().ok()),
        Some(tag.as_str()),
        "304 ETag mismatch on {path}"
    );
}

pub(crate) async fn assert_no_store_never_304(http: &Http, reader: &Reader, path: &str) {
    let first = get_browser(http, reader, path).await;
    assert_eq!(first.status(), StatusCode::OK, "no-store GET {path}");
    assert!(
        first.headers().get(header::ETAG).is_none(),
        "no ETag {path}"
    );
    let cc = first
        .headers()
        .get(header::CACHE_CONTROL)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    assert!(cc.contains("no-store"), "{path} Cache-Control={cc}");

    let second = get_browser_inm(http, reader, path, "\"deadbeef\"").await;
    assert_eq!(second.status(), StatusCode::OK, "must never 304 {path}");
    assert!(
        second.headers().get(header::ETAG).is_none(),
        "no ETag on INM {path}"
    );
}

pub(crate) async fn publish_entity_event(
    f: &Fixture,
    project: &str,
    entity_kind: &str,
    entity_id: &str,
) {
    let event = checklist_store_events::EventDraft {
        id: uuid::Uuid::new_v4(),
        project_id: Some(project.to_owned()),
        actor: "fixture".into(),
        kind: format!("{entity_kind}_created"),
        entity_kind: Some(entity_kind.to_owned()),
        entity_id: Some(entity_id.to_owned()),
        entity_revision: Some(1),
        visibility: "conversation".into(),
        visibility_key: None,
        owner_proof_id: None,
        payload: json!({}),
    };
    let tx = f.pool.begin().await.unwrap();
    checklist_store_events::finish_transaction(tx, vec![event], false)
        .await
        .unwrap();
}

pub(crate) async fn read_sse_changes(http: &Http, reader: &Reader, after: &str) -> Vec<Value> {
    let mut resp = http
        .browser_request(&http.gateway, Method::GET, "/v1/events", reader)
        .header("Last-Event-ID", after)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let mut raw = String::new();
    while !raw.contains("event: ready\n") {
        let bytes = resp.chunk().await.unwrap().unwrap();
        raw.push_str(std::str::from_utf8(&bytes).unwrap());
    }
    raw.split("\n\n")
        .filter(|block| block.starts_with("event: change\n"))
        .filter_map(|block| block.lines().find_map(|l| l.strip_prefix("data: ")))
        .map(|data| serde_json::from_str(data).unwrap())
        .collect()
}
