//! Issue, comment, timeline, asset and attachment handlers for the fake Gitea server.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse as _, Response};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::gitea_adapter::fixtures::{
    GITEA_HOST, PRIMARY_SCOPE_ID, RATE_LIMITED_SCOPE_ID, issue_11_assets, issue_11_timeline,
    user_fixture,
};
use crate::gitea_adapter::mock_server::{MockGiteaState, check_auth, paginate_json_array};

type SharedState = State<Arc<Mutex<MockGiteaState>>>;
type IssuePath = Path<(String, String, u64)>;

pub(crate) async fn handle_list_issues(
    State(state): State<Arc<Mutex<MockGiteaState>>>,
    headers: HeaderMap,
    Path((owner, repo)): Path<(String, String)>,
    Query(params): Query<BTreeMap<String, String>>,
) -> Response {
    if let Err(resp) = check_auth(&headers, &state) {
        return resp;
    }
    let slug = format!("{owner}/{repo}");
    if slug.eq_ignore_ascii_case(RATE_LIMITED_SCOPE_ID) {
        let mut resp = (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({ "message": "rate limit exceeded" })),
        )
            .into_response();
        resp.headers_mut()
            .insert("retry-after", HeaderValue::from_static("60"));
        return resp;
    }
    if !slug.eq_ignore_ascii_case(PRIMARY_SCOPE_ID) {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "message": "Not Found" })),
        )
            .into_response();
    }
    let items = collect_listed_issues(&state, &params);
    let null_empty = state.lock().expect("lock state").return_null_empty_lists;
    paginate_json_array(items, &params, null_empty)
}

fn collect_listed_issues(
    state: &Arc<Mutex<MockGiteaState>>,
    params: &BTreeMap<String, String>,
) -> Vec<Value> {
    let mut guard = state.lock().expect("lock state");
    guard.recorded_issue_queries.push(params.clone());
    let issues_only = params.get("type").map(String::as_str) == Some("issues");
    let inject_pr = guard.inject_pr_even_when_issues_requested;
    let include_closed = params.get("state").map(String::as_str) == Some("all");
    let mut out = Vec::new();
    for (&num, issue) in &guard.issues {
        if num == 98 {
            continue;
        }
        let is_pr = !issue["pull_request"].is_null();
        if is_pr && issues_only && !inject_pr {
            continue;
        }
        if !include_closed && issue["state"].as_str() != Some("open") {
            continue;
        }
        out.push(issue.clone());
    }
    out
}

pub(crate) async fn handle_get_issue(
    State(state): State<Arc<Mutex<MockGiteaState>>>,
    headers: HeaderMap,
    Path((_owner, _repo, index)): Path<(String, String, u64)>,
) -> Response {
    if let Err(resp) = check_auth(&headers, &state) {
        return resp;
    }
    let guard = state.lock().expect("lock state");
    match guard.issues.get(&index) {
        Some(issue) => (StatusCode::OK, Json(issue.clone())).into_response(),
        None => not_found_json("Issue not found"),
    }
}

pub(crate) async fn handle_patch_issue(
    State(state): SharedState,
    headers: HeaderMap,
    Path((_, _, index)): IssuePath,
    Json(payload): Json<Value>,
) -> Response {
    with_authed_mut_state(&state, &headers, |guard| {
        let Some(issue) = guard.issues.get_mut(&index) else {
            return not_found_json("Issue not found");
        };
        if let Some(new_state) = payload.get("state").and_then(Value::as_str) {
            issue["state"] = Value::String(new_state.to_owned());
        }
        let updated = issue.clone();
        guard.state_patch_count += 1;
        (StatusCode::OK, Json(updated)).into_response()
    })
}

pub(crate) async fn handle_list_comments(
    State(state): State<Arc<Mutex<MockGiteaState>>>,
    headers: HeaderMap,
    Path((_owner, _repo, index)): Path<(String, String, u64)>,
    Query(params): Query<BTreeMap<String, String>>,
) -> Response {
    if let Err(resp) = check_auth(&headers, &state) {
        return resp;
    }
    let (comments, null_empty) = {
        let guard = state.lock().expect("lock state");
        (
            guard.comments.get(&index).cloned().unwrap_or_default(),
            guard.return_null_empty_lists,
        )
    };
    paginate_json_array(comments, &params, null_empty)
}

#[derive(Deserialize)]
pub(crate) struct CommentPayload {
    body: Option<String>,
}

pub(crate) async fn handle_post_comment(
    Path((_, _, index)): IssuePath,
    State(state): SharedState,
    headers: HeaderMap,
    Json(payload): Json<CommentPayload>,
) -> Response {
    with_authed_mut_state(&state, &headers, |guard| {
        if guard.reject_comment_write_scope {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({
                    "message": "token does not have at least one of required scope(s): required=[write:issue], token scope=read:organization,write:package,read:repository,read:issue,read:user"
                })),
            )
                .into_response();
        }
        guard.next_comment_id += 1;
        let id = guard.next_comment_id;
        guard.comment_post_count += 1;
        let created = json!({
            "id": id,
            "body": payload.body.unwrap_or_default(),
            "user": user_fixture(),
            "created_at": "2026-12-26T08:00:00Z",
            "updated_at": "2026-12-26T08:00:00Z"
        });
        guard
            .comments
            .entry(index)
            .or_default()
            .push(created.clone());
        if let Some(issue) = guard.issues.get_mut(&index) {
            let next = issue["comments"].as_u64().unwrap_or(0) + 1;
            issue["comments"] = json!(next);
        }
        (StatusCode::CREATED, Json(created)).into_response()
    })
}

fn with_authed_mut_state(
    state: &Arc<Mutex<MockGiteaState>>,
    headers: &HeaderMap,
    handler: impl FnOnce(&mut MockGiteaState) -> Response,
) -> Response {
    if let Err(resp) = check_auth(headers, state) {
        return resp;
    }
    let mut guard = state.lock().expect("lock state");
    handler(&mut guard)
}

pub(crate) async fn handle_timeline(
    State(state): State<Arc<Mutex<MockGiteaState>>>,
    headers: HeaderMap,
    Path((_owner, _repo, index)): Path<(String, String, u64)>,
) -> Response {
    handle_optional_subresource(&state, &headers, index, issue_11_timeline)
}

pub(crate) async fn handle_assets(
    State(state): State<Arc<Mutex<MockGiteaState>>>,
    headers: HeaderMap,
    Path((_owner, _repo, index)): Path<(String, String, u64)>,
) -> Response {
    handle_optional_subresource(&state, &headers, index, issue_11_assets)
}

fn handle_optional_subresource(
    state: &Arc<Mutex<MockGiteaState>>,
    headers: &HeaderMap,
    index: u64,
    seed: fn() -> Vec<Value>,
) -> Response {
    if let Err(resp) = check_auth(headers, state) {
        return resp;
    }
    let (disabled, null_empty) = {
        let guard = state.lock().expect("lock state");
        (
            guard.disable_timeline_and_assets,
            guard.return_null_empty_lists,
        )
    };
    if disabled {
        return not_found_json("Not Found");
    }
    let rows = if index == 11 { seed() } else { Vec::new() };
    let body = if rows.is_empty() && null_empty {
        Value::Null
    } else {
        Value::Array(rows)
    };
    (StatusCode::OK, Json(body)).into_response()
}

pub(crate) async fn handle_attachment(
    State(state): State<Arc<Mutex<MockGiteaState>>>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Response {
    if let Err(resp) = check_auth(&headers, &state) {
        return resp;
    }
    match name.as_str() {
        "small.png" => {
            let mut resp = (StatusCode::OK, b"\x89PNG\r\n\x1a\nsmall".to_vec()).into_response();
            resp.headers_mut()
                .insert("content-type", HeaderValue::from_static("image/png"));
            resp
        }
        "crash.log" => (StatusCode::OK, b"panic: index out of bounds".to_vec()).into_response(),
        "huge.bin" => (StatusCode::OK, vec![b'X'; 1024]).into_response(),
        "denied.zip" => (StatusCode::FORBIDDEN, b"forbidden".to_vec()).into_response(),
        "redirect-ok" => redirect_to(&format!("https://{GITEA_HOST}/attachments/small.png")),
        "redirect-evil" => redirect_to("https://evil.example.net/leak.bin"),
        _ => (StatusCode::NOT_FOUND, b"missing".to_vec()).into_response(),
    }
}

fn redirect_to(location: &str) -> Response {
    let mut resp = StatusCode::FOUND.into_response();
    resp.headers_mut().insert(
        "location",
        HeaderValue::from_str(location).expect("valid redirect location"),
    );
    resp
}

fn not_found_json(msg: &str) -> Response {
    (StatusCode::NOT_FOUND, Json(json!({ "message": msg }))).into_response()
}
