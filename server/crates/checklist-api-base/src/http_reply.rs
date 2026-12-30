//! Shared HTTP error envelopes and conditional view replies.

use crate::{
    ProjectResponse,
    headers::{no_store, single_if_none_match_matches},
};
use axum::{
    http::{Extensions, HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use checklist_store_core::Error;
use serde_json::{Value, json};
use uuid::Uuid;

pub fn error_envelope(
    code: &str,
    details: Value,
    command_id: Option<Uuid>,
    outcome: &str,
) -> Value {
    let mut wire = json!({
        "error": { "code": code, "message": code, "details": details },
        "request_id": Uuid::new_v4(),
    });
    if let Some(id) = command_id {
        wire["command_id"] = json!(id);
        wire["command_outcome"] = json!(outcome);
    }
    wire
}

pub fn project_no_store(
    project: ProjectResponse,
    ext: &Extensions,
    status: StatusCode,
    wire: &Value,
) -> Response {
    let mut response = project(ext, wire);
    if response.status().is_success() {
        *response.status_mut() = status;
    }
    no_store(&mut response);
    response
}

pub fn conditional_view_response(
    project: ProjectResponse,
    ext: &Extensions,
    headers: &HeaderMap,
    data: &Value,
    etag: Option<&str>,
) -> Result<Response, Error> {
    let unchanged = match etag {
        Some(expected) => single_if_none_match_matches(headers, expected)?,
        None => false,
    };
    let mut response = if unchanged {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        project(ext, &json!({ "data": data }))
    };
    if let Some(expected) = etag.filter(|_| unchanged || response.status().is_success()) {
        let value = HeaderValue::from_str(expected).map_err(|_| Error::Conflict)?;
        response.headers_mut().insert(header::ETAG, value);
        response.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-cache"),
        );
    } else {
        no_store(&mut response);
    }
    Ok(response)
}
