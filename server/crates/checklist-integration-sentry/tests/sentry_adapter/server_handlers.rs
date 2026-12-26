//! Fake Sentry issue, event, comment, attachment, repository and release HTTP handlers.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

use crate::server::{FakeSentryState, SharedState, check_auth, record_hit};

fn authorize_hit(state: &SharedState, headers: &HeaderMap, path: &str) -> Result<(), Response> {
    record_hit(state, path);
    check_auth(headers).map(|_| ())
}

fn with_authorized_mut(
    state: &SharedState,
    headers: &HeaderMap,
    path: &str,
    op: impl FnOnce(&mut FakeSentryState) -> Response,
) -> Response {
    if let Err(resp) = authorize_hit(state, headers, path) {
        return resp;
    }
    let mut guard = state.lock().expect("lock");
    op(&mut guard)
}

pub(crate) async fn handle_issue_get(
    State(state): State<SharedState>,
    Path((org, issue_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let path = format!("/api/0/organizations/{org}/issues/{issue_id}/");
    if let Err(resp) = authorize_hit(&state, &headers, &path) {
        return resp;
    }
    let found = state
        .lock()
        .expect("lock")
        .issues
        .iter()
        .find(|i| i["id"].as_str() == Some(issue_id.as_str()))
        .cloned();
    match found {
        Some(issue) => Json(issue).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({ "detail": "Not found" })),
        )
            .into_response(),
    }
}

pub(crate) async fn handle_issue_put(
    State(state): State<SharedState>,
    Path((org, issue_id)): Path<(String, String)>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let path = format!("PUT /api/0/organizations/{org}/issues/{issue_id}/");
    with_authorized_mut(&state, &headers, &path, |guard| {
        guard.recorded_puts.push((issue_id.clone(), body.clone()));
        let Some(issue) = guard
            .issues
            .iter_mut()
            .find(|i| i["id"].as_str() == Some(issue_id.as_str()))
        else {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "detail": "Not found" })),
            )
                .into_response();
        };
        if let Some(status) = body.get("status").and_then(Value::as_str) {
            issue["status"] = Value::String(status.to_owned());
        }
        Json(issue.clone()).into_response()
    })
}

pub(crate) async fn handle_event_get(
    State(state): State<SharedState>,
    Path((org, issue_id, selector)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Response {
    let path = format!("/api/0/organizations/{org}/issues/{issue_id}/events/{selector}/");
    if let Err(resp) = authorize_hit(&state, &headers, &path) {
        return resp;
    }
    let found = state
        .lock()
        .expect("lock")
        .events
        .get(&(issue_id, selector))
        .cloned();
    match found {
        Some(ev) => Json(ev).into_response(),
        None => (StatusCode::NOT_FOUND, Json(json!({ "detail": "No event" }))).into_response(),
    }
}

pub(crate) async fn handle_comments_get(
    State(state): State<SharedState>,
    Path((org, issue_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let path = format!("/api/0/organizations/{org}/issues/{issue_id}/comments/");
    if let Err(resp) = authorize_hit(&state, &headers, &path) {
        return resp;
    }
    let guard = state.lock().expect("lock");
    let exists = guard
        .issues
        .iter()
        .any(|i| i["id"].as_str() == Some(issue_id.as_str()));
    if !exists {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "detail": "Not found" })),
        )
            .into_response();
    }
    let comments = guard.comments.get(&issue_id).cloned().unwrap_or_default();
    Json(comments).into_response()
}

pub(crate) async fn handle_comments_post(
    headers: HeaderMap,
    State(state): State<SharedState>,
    Path((org, issue_id)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> Response {
    let path = format!("POST /api/0/organizations/{org}/issues/{issue_id}/comments/");
    with_authorized_mut(&state, &headers, &path, |guard| {
        let text = body["text"].as_str().unwrap_or_default().to_owned();
        guard.next_comment_id += 1;
        let id = guard.next_comment_id.to_string();
        let comment = json!({
            "id": id,
            "data": { "text": text },
            "dateCreated": "2026-12-26T18:00:00Z",
            "user": { "name": "Checklist", "username": "checklist-integration" }
        });
        guard
            .comments
            .entry(issue_id)
            .or_default()
            .push(comment.clone());
        (StatusCode::CREATED, Json(comment)).into_response()
    })
}

pub(crate) async fn handle_attachments_list(
    State(state): State<SharedState>,
    Path((org, project, event_id)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Response {
    let path = format!("/api/0/projects/{org}/{project}/events/{event_id}/attachments/");
    if let Err(resp) = authorize_hit(&state, &headers, &path) {
        return resp;
    }
    let guard = state.lock().expect("lock");
    if guard.attachment_list_forbidden {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "detail": "You do not have attachment access permissions" })),
        )
            .into_response();
    }
    let list = guard
        .attachments_list
        .get(&event_id)
        .cloned()
        .unwrap_or_else(|| json!([]));
    Json(list).into_response()
}

pub(crate) async fn handle_attachment_download(
    State(state): State<SharedState>,
    Path((org, project, event_id, att_id)): Path<(String, String, String, String)>,
    headers: HeaderMap,
) -> Response {
    let path = format!("/api/0/projects/{org}/{project}/events/{event_id}/attachments/{att_id}/");
    if let Err(resp) = authorize_hit(&state, &headers, &path) {
        return resp;
    }
    match att_id.as_str() {
        "att-ok" => {
            let mut hdrs = HeaderMap::new();
            hdrs.insert("content-type", HeaderValue::from_static("image/png"));
            (StatusCode::OK, hdrs, vec![0x89u8; 128]).into_response()
        }
        "att-big" => (StatusCode::OK, vec![0xABu8; 4096]).into_response(),
        "att-denied" => (
            StatusCode::FORBIDDEN,
            Json(json!({ "detail": "Attachment access role required" })),
        )
            .into_response(),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

pub(crate) async fn handle_repos(
    State(state): State<SharedState>,
    Path(org): Path<String>,
    headers: HeaderMap,
) -> Response {
    let path = format!("/api/0/organizations/{org}/repos/");
    if let Err(resp) = authorize_hit(&state, &headers, &path) {
        return resp;
    }
    Json(state.lock().expect("lock").repos.clone()).into_response()
}

pub(crate) async fn handle_releases(
    State(state): State<SharedState>,
    Path((org, project)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let path = format!("/api/0/projects/{org}/{project}/releases/");
    if let Err(resp) = authorize_hit(&state, &headers, &path) {
        return resp;
    }
    Json(state.lock().expect("lock").releases.clone()).into_response()
}
