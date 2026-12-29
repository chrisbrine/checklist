//! Fake GitHub REST server routes for issues, comments, timeline, sub-issues and attachments.

use std::collections::BTreeMap;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::fixtures;
use crate::server::{
    ETAG_SUDOKU, FakeGitHubState, add_next_link, check_pat_or_app_token, json_error, parse_usize,
};

pub(crate) async fn list_issues(
    State(state): State<FakeGitHubState>,
    headers: HeaderMap,
    Path((owner, repo)): Path<(String, String)>,
    Query(params): Query<BTreeMap<String, String>>,
) -> Response {
    if let Err(resp) = check_pat_or_app_token(&headers) {
        return resp;
    }
    let slug = format!("{owner}/{repo}");
    if slug == "acme/rate-limited" {
        return rate_limited_response(&state).await;
    }
    if slug != "acme/sudoku" {
        return json_error(StatusCode::NOT_FOUND, "Not Found");
    }
    if headers.get("if-none-match").and_then(|v| v.to_str().ok()) == Some(ETAG_SUDOKU) {
        let mut resp = StatusCode::NOT_MODIFIED.into_response();
        resp.headers_mut()
            .insert("etag", HeaderValue::from_static(ETAG_SUDOKU));
        return resp;
    }
    let since_filter = params
        .get("since")
        .and_then(|raw| OffsetDateTime::parse(raw, &Rfc3339).ok());
    let guard = state.inner.lock().await;
    let mut items: Vec<Value> = guard
        .issues
        .values()
        .filter(|issue| matches_since(issue, since_filter))
        .cloned()
        .collect();
    items.sort_by(|a, b| b["updated_at"].as_str().cmp(&a["updated_at"].as_str()));
    let per_page = parse_usize(&params, "per_page", 100);
    let page = parse_usize(&params, "page", 1).max(1);
    let start = (page - 1).saturating_mul(per_page);
    let slice: Vec<Value> = items.iter().skip(start).take(per_page).cloned().collect();
    let has_next = start + slice.len() < items.len();
    let mut resp = Json(Value::Array(slice)).into_response();
    resp.headers_mut()
        .insert("etag", HeaderValue::from_static(ETAG_SUDOKU));
    if has_next {
        add_next_link(
            &mut resp,
            &format!("/repos/{owner}/{repo}/issues"),
            page + 1,
            per_page,
        );
    }
    resp
}

async fn rate_limited_response(state: &FakeGitHubState) -> Response {
    let use_403 = state.inner.lock().await.rate_limit_mode_403;
    if use_403 {
        let mut resp = json_error(StatusCode::FORBIDDEN, "API rate limit exceeded");
        resp.headers_mut()
            .insert("x-ratelimit-remaining", HeaderValue::from_static("0"));
        resp.headers_mut()
            .insert("x-ratelimit-reset", HeaderValue::from_static("1798300000"));
        resp
    } else {
        let mut resp = json_error(StatusCode::TOO_MANY_REQUESTS, "Secondary rate limit");
        resp.headers_mut()
            .insert("retry-after", HeaderValue::from_static("120"));
        resp
    }
}

pub(crate) async fn get_issue(
    State(state): State<FakeGitHubState>,
    headers: HeaderMap,
    Path((owner, repo, number)): Path<(String, String, u64)>,
) -> Response {
    if let Err(resp) = check_pat_or_app_token(&headers) {
        return resp;
    }
    if format!("{owner}/{repo}") != "acme/sudoku" {
        return json_error(StatusCode::NOT_FOUND, "Not Found");
    }
    if number == 105 {
        return Json(fixtures::issue_105_transferred()).into_response();
    }
    if number == 106 {
        return json_error(StatusCode::GONE, "This issue was deleted");
    }
    let guard = state.inner.lock().await;
    match guard.issues.get(&number) {
        Some(issue) => Json(issue.clone()).into_response(),
        None => json_error(StatusCode::NOT_FOUND, "Issue not found"),
    }
}

pub(crate) async fn patch_issue(
    State(state): State<FakeGitHubState>,
    headers: HeaderMap,
    Path((owner, repo, number)): Path<(String, String, u64)>,
    Json(body): Json<Value>,
) -> Response {
    if let Err(resp) = check_pat_or_app_token(&headers) {
        return resp;
    }
    if format!("{owner}/{repo}") != "acme/sudoku" {
        return json_error(StatusCode::NOT_FOUND, "Not Found");
    }
    let mut guard = state.inner.lock().await;
    guard.patch_log.push((number, body.clone()));
    let Some(issue) = guard.issues.get_mut(&number) else {
        return json_error(StatusCode::NOT_FOUND, "Issue not found");
    };
    if let Some(st) = body.get("state").and_then(Value::as_str) {
        issue["state"] = Value::String(st.to_owned());
    }
    if let Some(reason) = body.get("state_reason") {
        issue["state_reason"] = reason.clone();
    }
    Json(issue.clone()).into_response()
}

pub(crate) async fn list_comments(
    State(state): State<FakeGitHubState>,
    headers: HeaderMap,
    Path((owner, repo, number)): Path<(String, String, u64)>,
    Query(params): Query<BTreeMap<String, String>>,
) -> Response {
    if let Err(resp) = check_pat_or_app_token(&headers) {
        return resp;
    }
    let guard = state.inner.lock().await;
    let all = guard.comments.get(&number).cloned().unwrap_or_default();
    let page = parse_usize(&params, "page", 1).max(1);
    let per_page = if number == 101 && all.len() >= 2 && page == 1 {
        1
    } else {
        parse_usize(&params, "per_page", 100)
    };
    let start = if number == 101 && page > 1 {
        page - 1
    } else {
        (page - 1).saturating_mul(per_page)
    };
    let slice: Vec<Value> = all.iter().skip(start).take(per_page).cloned().collect();
    let has_next = start + slice.len() < all.len();
    let mut resp = Json(Value::Array(slice)).into_response();
    if has_next {
        add_next_link(
            &mut resp,
            &format!("/repos/{owner}/{repo}/issues/{number}/comments"),
            page + 1,
            per_page,
        );
    }
    resp
}

pub(crate) async fn create_comment(
    State(state): State<FakeGitHubState>,
    headers: HeaderMap,
    Path((_owner, _repo, number)): Path<(String, String, u64)>,
    Json(body): Json<Value>,
) -> Response {
    if let Err(resp) = check_pat_or_app_token(&headers) {
        return resp;
    }
    let mut guard = state.inner.lock().await;
    let id = guard.next_comment_id;
    guard.next_comment_id += 1;
    let created = json!({
        "id": id,
        "user": { "login": "checklist[bot]", "type": "Bot" },
        "body": body["body"].as_str().unwrap_or_default(),
        "created_at": "2026-12-26T10:15:00Z",
        "updated_at": "2026-12-26T10:15:00Z"
    });
    guard
        .comments
        .entry(number)
        .or_default()
        .push(created.clone());
    if let Some(issue) = guard.issues.get_mut(&number) {
        let next = issue["comments"].as_u64().unwrap_or(0) + 1;
        issue["comments"] = json!(next);
    }
    (StatusCode::CREATED, Json(created)).into_response()
}

pub(crate) async fn list_timeline(
    headers: HeaderMap,
    Path((_owner, _repo, number)): Path<(String, String, u64)>,
) -> Response {
    if let Err(resp) = check_pat_or_app_token(&headers) {
        return resp;
    }
    let items = if number == 101 {
        fixtures::timeline_101()
    } else {
        Vec::new()
    };
    Json(Value::Array(items)).into_response()
}

pub(crate) async fn list_sub_issues(
    headers: HeaderMap,
    Path((_owner, _repo, number)): Path<(String, String, u64)>,
) -> Response {
    if let Err(resp) = check_pat_or_app_token(&headers) {
        return resp;
    }
    if number == 101 {
        Json(Value::Array(fixtures::sub_issues_101())).into_response()
    } else {
        json_error(StatusCode::NOT_FOUND, "Sub-issues not enabled")
    }
}

pub(crate) async fn serve_attachment(
    State(state): State<FakeGitHubState>,
    headers: HeaderMap,
    Path((host, path)): Path<(String, String)>,
) -> Response {
    let has_auth = headers.contains_key("authorization");
    let full = format!("{host}/{path}");
    state
        .inner
        .lock()
        .await
        .attachment_auth_log
        .push((full.clone(), has_auth));
    match full.as_str() {
        "objects.githubusercontent.com/assets/ok.png"
        | "objects.githubusercontent.com/signed/redirect-ok.png" => {
            bytes_response(StatusCode::OK, "image/png", b"PNG-OK-BYTES")
        }
        "objects.githubusercontent.com/assets/huge.bin" => bytes_response(
            StatusCode::OK,
            "application/octet-stream",
            &vec![b'Z'; 4096],
        ),
        "private-user-images.githubusercontent.com/assets/denied.png" => {
            json_error(StatusCode::FORBIDDEN, "Attachment access denied")
        }
        "github.com/user-attachments/assets/redirect-ok.png" => {
            redirect_response("https://objects.githubusercontent.com/signed/redirect-ok.png")
        }
        "github.com/user-attachments/assets/redirect-evil.png" => {
            redirect_response("https://evil.example.net/steal.png")
        }
        _ => json_error(StatusCode::NOT_FOUND, "Attachment not found"),
    }
}

fn bytes_response(status: StatusCode, content_type: &'static str, payload: &[u8]) -> Response {
    let mut resp = (status, payload.to_vec()).into_response();
    resp.headers_mut()
        .insert("content-type", HeaderValue::from_static(content_type));
    resp
}

fn redirect_response(location: &'static str) -> Response {
    let mut resp = StatusCode::FOUND.into_response();
    resp.headers_mut()
        .insert("location", HeaderValue::from_static(location));
    resp
}

fn matches_since(issue: &Value, since: Option<OffsetDateTime>) -> bool {
    let Some(cutoff) = since else {
        return true;
    };
    issue["updated_at"]
        .as_str()
        .and_then(|ts| OffsetDateTime::parse(ts, &Rfc3339).ok())
        .is_none_or(|updated| updated >= cutoff)
}
