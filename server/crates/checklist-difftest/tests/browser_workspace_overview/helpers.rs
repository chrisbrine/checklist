use crate::fixtures::{Fixture, Key};
use crate::net::Http;
use crate::reader::{self, LOGIN, ORIGIN, Reader};
use crate::shared_pages;
use checklist_api_identity::owner_workspace;
use checklist_domain::browser_selector;
use checklist_domain::identity::BrowserCapability;
use checklist_store_identity::browser::BrowserGrantRevocation;
use reqwest::{Method, RequestBuilder, StatusCode};
use serde_json::{Value, json};
use uuid::Uuid;

pub(crate) fn p1(project_id: &str) -> String {
    browser_selector::encode(project_id).expect("canonical p1 selector")
}

pub(crate) fn browser_get(http: &Http, reader: &Reader, path: &str) -> RequestBuilder {
    http.browser_request(&http.gateway, Method::GET, path, reader)
}

pub(crate) fn owner_web_get(http: &Http, fixture: &Fixture, path: &str) -> RequestBuilder {
    http.native
        .get(format!("{}/v1/owner/web{path}", http.url))
        .bearer_auth(&fixture.owner.access_token)
}

pub(crate) async fn get_no_store_data(request: RequestBuilder) -> Value {
    let response = request.send().await.expect("send request");
    let (status, url) = (response.status(), response.url().to_string());
    let cache = response
        .headers()
        .get("cache-control")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let etag = response.headers().get("etag").is_some();
    let text = response.text().await.expect("response body");
    assert_eq!(status, StatusCode::OK, "unexpected status: {text}");
    assert_eq!(cache, "no-store", "workspace snapshot must be no-store");
    assert!(!etag, "workspace snapshot must not emit ETag");
    let body: Value = serde_json::from_str(&text).expect("json response");
    shared_pages::check(&url, &body);
    body["data"].clone()
}

pub(crate) async fn get_json_with_etag(request: RequestBuilder) -> (Value, Option<String>) {
    let response = request.send().await.expect("send request");
    let (status, url) = (response.status(), response.url().to_string());
    let etag = response
        .headers()
        .get("etag")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let text = response.text().await.expect("response body");
    assert_eq!(status, StatusCode::OK, "unexpected status: {text}");
    let body: Value = serde_json::from_str(&text).expect("json response");
    shared_pages::check(&url, &body);
    (body["data"].clone(), etag)
}

pub(crate) async fn get_error(request: RequestBuilder) -> (StatusCode, String) {
    let response = request.send().await.expect("send error request");
    let status = response.status();
    let text = response.text().await.expect("error body");
    let code = serde_json::from_str::<Value>(&text)
        .ok()
        .and_then(|v| v["error"]["code"].as_str().map(str::to_owned))
        .unwrap_or_default();
    (status, code)
}

pub(crate) async fn enroll_scoped(
    fixture: &Fixture,
    grants: &[(&str, &[BrowserCapability])],
) -> Reader {
    let issuer = Uuid::new_v4().to_string();
    let session = checklist_domain::identity::encode_secret(&[9; 16]);
    let peer = checklist_store_runtime::identity::BrowserPeer {
        login: LOGIN,
        origin: ORIGIN,
        session: &session,
    };
    let key = Key::new();
    let payload: Vec<Value> = grants
        .iter()
        .map(|(project_id, caps)| json!({"project_id": project_id, "capabilities": caps}))
        .collect();
    let approved = reader::approve_projects(fixture, &issuer, &key, Value::Array(payload)).await;
    let credentials = reader::pair(fixture, &approved, &issuer, &key, peer).await;
    Reader {
        credentials,
        key,
        session,
    }
}

pub(crate) async fn revoke_project_grant(
    fixture: &Fixture,
    reader: &Reader,
    project_id: &str,
    expected_generation: i64,
) {
    let revoke = reader.revoke(Some(BrowserGrantRevocation {
        project_id: project_id.to_owned(),
        expected_generation,
    }));
    fixture
        .service
        .revoke_browser_reader(&fixture.operator, revoke)
        .await
        .expect("revoke browser project grant");
}

pub(crate) async fn fetch_native_overview(
    http: &Http,
    fixture: &Fixture,
    params: &[(&str, &str)],
) -> Value {
    let mut url = reqwest::Url::parse(&http.url).unwrap();
    url.set_path(owner_workspace::PATH);
    url.query_pairs_mut().extend_pairs(params.iter().copied());
    let response = http
        .native
        .get(url)
        .bearer_auth(&fixture.owner.access_token)
        .send()
        .await
        .expect("native workspace request");
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = serde_json::from_str(&response.text().await.unwrap()).unwrap();
    body["data"].clone()
}
