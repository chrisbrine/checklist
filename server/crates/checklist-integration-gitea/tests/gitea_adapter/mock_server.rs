//! In-process fake Gitea REST `/api/v1` HTTP server built with `axum`.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::response::{IntoResponse as _, Response};
use axum::{Json, Router, extract, http, routing::get};
use serde_json::{Value, json};
use tokio::net::TcpListener;

use crate::gitea_adapter::fixtures::{
    TOKEN_EXPIRED, TOKEN_MISSING_SCOPES, TOKEN_REJECTED, TOKEN_VALID, action_issue_15,
    issue_11_comments, oversized_issue_14, primary_issue_11, primary_issue_12, pull_request_13,
    repo_fixtures, transferred_issue_98, user_fixture,
};
use crate::gitea_adapter::mock_issues::{
    handle_assets, handle_attachment, handle_get_issue, handle_list_comments, handle_list_issues,
    handle_patch_issue, handle_post_comment, handle_timeline,
};

#[derive(Default)]
pub(crate) struct MockGiteaState {
    pub(crate) issues: BTreeMap<u64, Value>,
    pub(crate) comments: BTreeMap<u64, Vec<Value>>,
    pub(crate) next_comment_id: u64,
    pub(crate) recorded_issue_queries: Vec<BTreeMap<String, String>>,
    pub(crate) recorded_auth_headers: Vec<String>,
    pub(crate) inject_pr_even_when_issues_requested: bool,
    pub(crate) disable_timeline_and_assets: bool,
    pub(crate) return_null_empty_lists: bool,
    pub(crate) force_empty_repos: bool,
    pub(crate) omit_oauth_scopes: bool,
    pub(crate) reject_issue_search_scope: bool,
    pub(crate) reject_comment_write_scope: bool,
    pub(crate) comment_post_count: usize,
    pub(crate) state_patch_count: usize,
}

impl MockGiteaState {
    fn seeded() -> Self {
        let mut issues = BTreeMap::new();
        for item in [
            primary_issue_11(),
            primary_issue_12(),
            pull_request_13(),
            oversized_issue_14(),
            action_issue_15(),
            transferred_issue_98(),
        ] {
            let num = item["number"].as_u64().expect("issue number");
            issues.insert(num, item);
        }
        let mut comments = BTreeMap::new();
        comments.insert(11, issue_11_comments());
        Self {
            issues,
            comments,
            next_comment_id: 9_000,
            ..Self::default()
        }
    }
}

pub(crate) struct MockGiteaServer {
    pub(crate) origin: String,
    pub(crate) state: Arc<Mutex<MockGiteaState>>,
}

pub(crate) async fn spawn_mock_gitea() -> MockGiteaServer {
    let state = Arc::new(Mutex::new(MockGiteaState::seeded()));
    let app = Router::new()
        .route("/api/v1/user", get(handle_user))
        .route("/api/v1/user/repos", get(handle_user_repos))
        .route("/api/v1/user/orgs", get(handle_orgs))
        .route("/api/v1/repos/search", get(handle_repo_search))
        .route("/api/v1/repos/issues/search", get(handle_issue_search))
        .route(
            "/api/v1/repos/{owner}/{repo}/issues",
            get(handle_list_issues),
        )
        .route(
            "/api/v1/repos/{owner}/{repo}/issues/{index}",
            get(handle_get_issue).patch(handle_patch_issue),
        )
        .route(
            "/api/v1/repos/{owner}/{repo}/issues/{index}/comments",
            get(handle_list_comments).post(handle_post_comment),
        )
        .route(
            "/api/v1/repos/{owner}/{repo}/issues/{index}/timeline",
            get(handle_timeline),
        )
        .route(
            "/api/v1/repos/{owner}/{repo}/issues/{index}/assets",
            get(handle_assets),
        )
        .route("/attachments/{name}", get(handle_attachment))
        .with_state(Arc::clone(&state));
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    MockGiteaServer {
        origin: format!("http://{addr}"),
        state,
    }
}

pub(crate) fn check_auth(
    headers: &http::HeaderMap,
    state: &Arc<Mutex<MockGiteaState>>,
) -> Result<String, Response> {
    let raw = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    state
        .lock()
        .expect("lock state")
        .recorded_auth_headers
        .push(raw.to_owned());
    let token = raw.strip_prefix("token ").unwrap_or_default();
    match token {
        TOKEN_VALID | TOKEN_MISSING_SCOPES => Ok(token.to_owned()),
        TOKEN_EXPIRED => Err((
            http::StatusCode::UNAUTHORIZED,
            Json(json!({ "message": "Access token has expired" })),
        )
            .into_response()),
        TOKEN_REJECTED | "" => Err((
            http::StatusCode::UNAUTHORIZED,
            Json(json!({ "message": "User does not exist" })),
        )
            .into_response()),
        _ => Err((
            http::StatusCode::UNAUTHORIZED,
            Json(json!({ "message": "Invalid token" })),
        )
            .into_response()),
    }
}

async fn handle_user(
    extract::State(state): extract::State<Arc<Mutex<MockGiteaState>>>,
    headers: http::HeaderMap,
) -> Response {
    let token = match check_auth(&headers, &state) {
        Ok(tok) => tok,
        Err(resp) => return resp,
    };
    let scopes = if token == TOKEN_MISSING_SCOPES {
        "read:user"
    } else {
        "read:repository, write:issue"
    };
    let mut resp = (http::StatusCode::OK, Json(user_fixture())).into_response();
    if !state.lock().expect("lock state").omit_oauth_scopes {
        resp.headers_mut().insert(
            "x-oauth-scopes",
            http::HeaderValue::from_str(scopes).expect("valid header"),
        );
    }
    resp
}

async fn handle_issue_search(
    extract::State(state): extract::State<Arc<Mutex<MockGiteaState>>>,
    headers: http::HeaderMap,
) -> Response {
    if let Err(resp) = check_auth(&headers, &state) {
        return resp;
    }
    if state.lock().expect("lock state").reject_issue_search_scope {
        return (
            http::StatusCode::FORBIDDEN,
            Json(json!({
                "message": "token does not have at least one of required scope(s): required=[read:issue], token scope=read:repository,read:user"
            })),
        )
            .into_response();
    }
    (http::StatusCode::OK, Json(json!([]))).into_response()
}

async fn handle_orgs(extract::Query(params): extract::Query<BTreeMap<String, String>>) -> Response {
    let orgs = vec![
        json!({"name":"Alpha","username":"Alpha"}),
        json!({"username":"legacy"}),
    ];
    paginate_json_array(orgs, &params, false)
}

async fn handle_user_repos(
    extract::State(state): extract::State<Arc<Mutex<MockGiteaState>>>,
    headers: http::HeaderMap,
    extract::Query(params): extract::Query<BTreeMap<String, String>>,
) -> Response {
    let token = match check_auth(&headers, &state) {
        Ok(tok) => tok,
        Err(resp) => return resp,
    };
    if token == TOKEN_MISSING_SCOPES {
        return (
            http::StatusCode::FORBIDDEN,
            Json(json!({
                "message": "token does not have at least one of required scope(s): [read:repository]"
            })),
        )
            .into_response();
    }
    let (repos, null_empty) = {
        let guard = state.lock().expect("lock state");
        let repos = if guard.force_empty_repos {
            Vec::new()
        } else {
            repo_fixtures()
        };
        (repos, guard.return_null_empty_lists)
    };
    paginate_json_array(repos, &params, null_empty)
}

async fn handle_repo_search(
    extract::State(state): extract::State<Arc<Mutex<MockGiteaState>>>,
    headers: http::HeaderMap,
    extract::Query(params): extract::Query<BTreeMap<String, String>>,
) -> Response {
    if let Err(resp) = check_auth(&headers, &state) {
        return resp;
    }
    let q = params
        .get("q")
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let (force_empty, null_empty) = {
        let guard = state.lock().expect("lock state");
        (guard.force_empty_repos, guard.return_null_empty_lists)
    };
    let matched: Vec<Value> = if force_empty {
        Vec::new()
    } else {
        repo_fixtures()
            .into_iter()
            .filter(|r| {
                r["full_name"]
                    .as_str()
                    .unwrap_or_default()
                    .to_ascii_lowercase()
                    .contains(&q)
            })
            .collect()
    };
    let total = matched.len();
    let data = if matched.is_empty() && null_empty {
        Value::Null
    } else {
        Value::Array(matched)
    };
    let mut resp = (
        http::StatusCode::OK,
        Json(json!({ "ok": true, "data": data })),
    )
        .into_response();
    resp.headers_mut().insert(
        "x-total-count",
        http::HeaderValue::from_str(&total.to_string()).expect("total header"),
    );
    resp
}

pub(crate) fn paginate_json_array(
    items: Vec<Value>,
    params: &BTreeMap<String, String>,
    null_when_empty: bool,
) -> Response {
    let total = items.len();
    let page = params
        .get("page")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(1)
        .max(1);
    let limit = params
        .get("limit")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(50)
        .max(1);
    let start = (page - 1).saturating_mul(limit);
    let slice: Vec<Value> = items.into_iter().skip(start).take(limit).collect();
    let body = if slice.is_empty() && null_when_empty {
        Value::Null
    } else {
        Value::Array(slice)
    };
    let mut resp = (http::StatusCode::OK, Json(body)).into_response();
    resp.headers_mut().insert(
        "x-total-count",
        http::HeaderValue::from_str(&total.to_string()).expect("x-total-count"),
    );
    resp
}
