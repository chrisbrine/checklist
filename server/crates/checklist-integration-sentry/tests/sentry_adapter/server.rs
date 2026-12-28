//! In-process `axum` fake Sentry control-plane and regional API v0 HTTP server.

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::get};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use tokio::net::TcpListener;

use crate::events::{latest_event_json, oversized_event_json, recommended_event_json};
use crate::fixtures::{
    TOKEN_EXPIRED, TOKEN_MISSING_WRITE, TOKEN_VALID, issue_1001_json, issue_1002_json,
    issue_2001_oversized_json, issue_3001_regressed_json, org_json, oversized_attachments_json,
    project_json,
};
use crate::server_handlers;

#[derive(Clone)]
pub(crate) struct FakeSentryState {
    pub(crate) region_url: String,
    pub(crate) second_region: Option<String>,
    pub(crate) omit_scopes: bool,
    pub(crate) denied_orgs: Vec<String>,
    pub(crate) one_org_per_page: bool,
    pub(crate) projects: Vec<Value>,
    pub(crate) issues: Vec<Value>,
    pub(crate) events: BTreeMap<(String, String), Value>,
    pub(crate) comments: BTreeMap<String, Vec<Value>>,
    pub(crate) attachments_list: BTreeMap<String, Value>,
    pub(crate) attachment_list_forbidden: bool,
    pub(crate) repos: Vec<Value>,
    pub(crate) releases: Vec<Value>,
    pub(crate) use_retry_after_header: bool,
    pub(crate) recorded_puts: Vec<(String, Value)>,
    pub(crate) recorded_queries: Vec<String>,
    pub(crate) hit_paths: Vec<String>,
    pub(crate) next_comment_id: u64,
}

impl FakeSentryState {
    pub(crate) fn new(region_url: &str) -> Self {
        let mut events = BTreeMap::new();
        events.insert(
            ("1001".to_owned(), "recommended".to_owned()),
            recommended_event_json(),
        );
        events.insert(
            ("1001".to_owned(), "latest".to_owned()),
            latest_event_json(),
        );
        events.insert(
            ("2001".to_owned(), "recommended".to_owned()),
            oversized_event_json(),
        );
        events.insert(
            ("2001".to_owned(), "latest".to_owned()),
            oversized_event_json(),
        );
        let mut attachments_list = BTreeMap::new();
        attachments_list.insert(
            "evt-rec-1001".to_owned(),
            json!([{ "id": "att-ok", "name": "screenshot.png", "mimetype": "image/png", "size": 128 }]),
        );
        attachments_list.insert("evt-big-2001".to_owned(), oversized_attachments_json());
        Self {
            region_url: region_url.to_owned(),
            second_region: None,
            omit_scopes: false,
            denied_orgs: Vec::new(),
            one_org_per_page: true,
            projects: vec![
                project_json("10", "sudoku-ios", "Sudoku iOS", "swift"),
                project_json("11", "sudoku-api", "Sudoku API", "rust"),
            ],
            issues: vec![
                issue_3001_regressed_json(),
                issue_1001_json(),
                issue_2001_oversized_json(),
                issue_1002_json(),
            ],
            events,
            comments: BTreeMap::new(),
            attachments_list,
            attachment_list_forbidden: false,
            repos: vec![json!({ "name": "acme/sudoku", "status": "active" })],
            releases: vec![json!({ "version": "com.acme.sudoku@2.4.1+113" })],
            use_retry_after_header: false,
            recorded_puts: Vec::new(),
            recorded_queries: Vec::new(),
            hit_paths: Vec::new(),
            next_comment_id: 500,
        }
    }
}

pub(crate) type SharedState = Arc<Mutex<FakeSentryState>>;

pub(crate) async fn spawn_fake_sentry(state: SharedState) -> String {
    let app = Router::new()
        .route("/api/0/", get(handle_auth_index))
        .route("/api/0/organizations/", get(handle_orgs))
        .route("/api/0/organizations/{org}/projects/", get(handle_projects))
        .route(
            "/api/0/organizations/{org}/repos/",
            get(server_handlers::handle_repos),
        )
        .route(
            "/api/0/projects/{org}/{project}/issues/",
            get(handle_project_issues),
        )
        .route(
            "/api/0/projects/{org}/{project}/releases/",
            get(server_handlers::handle_releases),
        )
        .route(
            "/api/0/organizations/{org}/issues/{issue_id}/",
            get(server_handlers::handle_issue_get).put(server_handlers::handle_issue_put),
        )
        .route(
            "/api/0/organizations/{org}/issues/{issue_id}/events/{selector}/",
            get(server_handlers::handle_event_get),
        )
        .route(
            "/api/0/organizations/{org}/issues/{issue_id}/comments/",
            get(server_handlers::handle_comments_get).post(server_handlers::handle_comments_post),
        )
        .route(
            "/api/0/projects/{org}/{project}/events/{event_id}/attachments/",
            get(server_handlers::handle_attachments_list),
        )
        .route(
            "/api/0/projects/{org}/{project}/events/{event_id}/attachments/{att_id}/",
            get(server_handlers::handle_attachment_download),
        )
        .with_state(state);
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind fake sentry");
    let addr = listener.local_addr().expect("local addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}")
}

pub(crate) fn check_auth(headers: &HeaderMap) -> Result<&'static str, Response> {
    let token = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .unwrap_or_default();
    match token {
        TOKEN_VALID => Ok(TOKEN_VALID),
        TOKEN_MISSING_WRITE => Ok(TOKEN_MISSING_WRITE),
        TOKEN_EXPIRED => Err((
            StatusCode::UNAUTHORIZED,
            Json(json!({ "detail": "Invalid token: token has expired" })),
        )
            .into_response()),
        _ => Err((
            StatusCode::UNAUTHORIZED,
            Json(json!({ "detail": "Invalid token" })),
        )
            .into_response()),
    }
}

pub(crate) fn record_hit(state: &SharedState, path: &str) {
    if let Ok(mut guard) = state.lock() {
        guard.hit_paths.push(path.to_owned());
    }
}

async fn handle_auth_index(State(state): State<SharedState>, headers: HeaderMap) -> Response {
    record_hit(&state, "/api/0/");
    let token = match check_auth(&headers) {
        Ok(tok) => tok,
        Err(resp) => return resp,
    };
    if state.lock().unwrap().omit_scopes {
        return Json(json!({"auth": {}})).into_response();
    }
    let scopes = if token == TOKEN_MISSING_WRITE {
        json!(["org:read", "project:read", "event:read"])
    } else {
        json!(["org:read", "project:read", "event:read", "event:write"])
    };
    Json(json!({ "auth": { "scopes": scopes } })).into_response()
}

async fn handle_orgs(
    State(state): State<SharedState>,
    headers: HeaderMap,
    Query(mut params): Query<BTreeMap<String, String>>,
) -> Response {
    record_hit(&state, "/api/0/organizations/");
    if let Err(resp) = check_auth(&headers) {
        return resp;
    }
    let guard = state.lock().expect("lock");
    let mut orgs = vec![org_json("acme", "Acme Corp", &guard.region_url)];
    if let Some(url) = &guard.second_region {
        orgs.push(org_json("beta", "Beta HQ", url));
    }
    if guard.one_org_per_page {
        params.insert("per_page".into(), "1".into());
    }
    paginate_response(orgs, &params, "per_page")
}

async fn handle_projects(
    State(state): State<SharedState>,
    Path(org): Path<String>,
    Query(params): Query<BTreeMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    record_hit(&state, &format!("/api/0/organizations/{org}/projects/"));
    if let Err(resp) = check_auth(&headers) {
        return resp;
    }
    let guard = state.lock().expect("lock");
    if guard.denied_orgs.contains(&org) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let all = guard.projects.clone();
    let filtered: Vec<Value> = match params.get("query") {
        Some(q) if !q.is_empty() => all
            .into_iter()
            .filter(|p| {
                p.to_string()
                    .to_ascii_lowercase()
                    .contains(&q.to_ascii_lowercase())
            })
            .collect(),
        _ => all,
    };
    paginate_response(filtered, &params, "per_page")
}

async fn handle_project_issues(
    State(state): State<SharedState>,
    Path((org, project)): Path<(String, String)>,
    Query(params): Query<BTreeMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    record_hit(&state, &format!("/api/0/projects/{org}/{project}/issues/"));
    if let Err(resp) = check_auth(&headers) {
        return resp;
    }
    if project == "rate-limited" {
        return rate_limited_response(&state);
    }
    let issues = {
        let mut guard = state.lock().expect("lock");
        let query_str = params
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("&");
        guard.recorded_queries.push(query_str);
        guard.issues.clone()
    };
    let filtered = filter_issues(issues, &params);
    paginate_response(filtered, &params, "limit")
}

fn rate_limited_response(state: &SharedState) -> Response {
    let use_retry_after = state.lock().expect("lock").use_retry_after_header;
    let mut hdrs = HeaderMap::new();
    if use_retry_after {
        hdrs.insert("retry-after", HeaderValue::from_static("120"));
    } else {
        hdrs.insert(
            "x-sentry-rate-limit-reset",
            HeaderValue::from_static("1798309000"),
        );
    }
    (
        StatusCode::TOO_MANY_REQUESTS,
        hdrs,
        Json(json!({ "detail": "Request was throttled." })),
    )
        .into_response()
}

fn filter_issues(issues: Vec<Value>, params: &BTreeMap<String, String>) -> Vec<Value> {
    let query = params.get("query").map(String::as_str).unwrap_or_default();
    let env_filter = params.get("environment").map(String::as_str);
    issues
        .into_iter()
        .filter(|item| issue_matches_filters(item, query, env_filter))
        .collect()
}

fn issue_matches_filters(item: &Value, query: &str, env_filter: Option<&str>) -> bool {
    if query.contains("is:unresolved") && item["status"].as_str() != Some("unresolved") {
        return false;
    }
    if let Some(level) = query
        .split_whitespace()
        .find_map(|tok| tok.strip_prefix("level:"))
        && !level.starts_with('[')
        && item["level"].as_str() != Some(level)
    {
        return false;
    }
    if let Some(env) = env_filter {
        let has_env = item["tags"]
            .as_array()
            .is_some_and(|tags| tags.iter().any(|tag| tag_matches_env(tag, env)));
        if !has_env {
            return false;
        }
    }
    true
}

fn tag_matches_env(tag: &Value, env: &str) -> bool {
    tag["key"].as_str() == Some("environment")
        && tag["topValues"]
            .as_array()
            .is_some_and(|vals| vals.iter().any(|v| v["value"].as_str() == Some(env)))
}

fn paginate_response(
    items: Vec<Value>,
    params: &BTreeMap<String, String>,
    limit_key: &str,
) -> Response {
    let offset = params
        .get("cursor")
        .and_then(|c| c.split(':').nth(1))
        .and_then(|n| n.parse::<usize>().ok())
        .unwrap_or(0);
    let page_size = params
        .get(limit_key)
        .and_then(|n| n.parse::<usize>().ok())
        .unwrap_or(25)
        .max(1);
    let end = (offset + page_size).min(items.len());
    let slice = if offset < items.len() {
        items[offset..end].to_vec()
    } else {
        Vec::new()
    };
    let has_more = end < items.len();
    let next_cursor = format!("0:{end}:0");
    let link = format!(
        "<https://us.sentry.io/api/0/next/?cursor={next_cursor}>; rel=\"next\"; results=\"{}\"; cursor=\"{next_cursor}\"",
        if has_more { "true" } else { "false" }
    );
    let mut hdrs = HeaderMap::new();
    if let Ok(val) = HeaderValue::from_str(&link) {
        hdrs.insert("link", val);
    }
    (StatusCode::OK, hdrs, Json(slice)).into_response()
}
