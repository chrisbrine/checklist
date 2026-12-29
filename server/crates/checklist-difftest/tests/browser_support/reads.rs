//! Browser and owner-web GETs. Suites check their own cache and privacy policies.

use crate::{
    browser_support::reader::enroll_projects,
    fixtures::{Fixture, PROJECT},
    net::Http,
    reader::Reader,
};
use axum::http::header;
use reqwest::{Method, Response};
use serde_json::{Value, json};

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
