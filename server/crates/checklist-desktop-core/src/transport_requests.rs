//! Request validation and origin-pinning helpers for `DesktopTransport`.

use crate::error::{DesktopError, DesktopResult};
use crate::key_store::validate_owner_token;
use crate::transport::OwnerCommandInput;
use checklist_client_transport::object::signed_url;
use checklist_wire::browser_write::command_body_limit;
use reqwest::header::HeaderValue;
use reqwest::{Request, RequestBuilder, Url};
use serde_json::Value;

const MAX_PATH_BYTES: usize = 16_384;

pub(crate) type SplitApiPath = (Vec<String>, Vec<(String, String)>);

pub(crate) fn build_command_body(input: &OwnerCommandInput<'_>) -> DesktopResult<Value> {
    if !input.args.is_object() {
        return Err(DesktopError::InvalidProtocol("command args must be a JSON object"));
    }
    let mut map = serde_json::Map::new();
    if let Some(project_id) = input.project_id {
        map.insert("project_id".to_owned(), Value::String(project_id.to_owned()));
    }
    map.insert("args".to_owned(), input.args.clone());
    map.insert("command_id".to_owned(), Value::String(input.command_id.to_string()));
    let body = Value::Object(map);
    let encoded = serde_json::to_vec(&body)
        .map_err(|_| DesktopError::InvalidProtocol("command body cannot be serialized"))?;
    if encoded.len() > command_body_limit(input.method) {
        return Err(DesktopError::InvalidProtocol("command body exceeds size limit"));
    }
    Ok(body)
}

pub(crate) fn split_api_path(path_and_query: &str) -> DesktopResult<SplitApiPath> {
    if path_and_query.len() > MAX_PATH_BYTES || !path_and_query.starts_with("/v1/") {
        return Err(DesktopError::InvalidOrigin("API path must be a relative /v1/ route"));
    }
    if path_and_query.contains("://") || path_and_query.contains('\\') {
        return Err(DesktopError::InvalidOrigin("cross-origin URL refused"));
    }
    let (raw_path, raw_query) = path_and_query.split_once('?').unwrap_or((path_and_query, ""));
    let segments: Vec<String> = raw_path
        .trim_start_matches('/')
        .split('/')
        .map(str::to_owned)
        .collect();
    if segments.iter().any(|part| part.is_empty() || part == "." || part == "..") {
        return Err(DesktopError::InvalidOrigin("malformed API path segment"));
    }
    let query = parse_query_pairs(raw_query)?;
    Ok((segments, query))
}

fn parse_query_pairs(raw_query: &str) -> DesktopResult<Vec<(String, String)>> {
    if raw_query.is_empty() {
        return Ok(Vec::new());
    }
    let parsed = Url::parse(&format!("https://checklist.invalid/?{raw_query}"))
        .map_err(|_| DesktopError::InvalidProtocol("malformed query string"))?;
    Ok(parsed
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect())
}

pub(crate) fn build_checked(builder: RequestBuilder, pinned: &Url) -> DesktopResult<Request> {
    let request = builder
        .build()
        .map_err(|_| DesktopError::InvalidProtocol("failed to build HTTP request"))?;
    if request.url().origin() != pinned.origin() {
        return Err(DesktopError::InvalidOrigin(
            "request escaped pinned server origin",
        ));
    }
    Ok(request)
}

pub(crate) fn parse_signed_transfer_url(raw: &str) -> DesktopResult<Url> {
    signed_url(&Value::String(raw.to_owned()), |_| false)
        .ok_or(DesktopError::InvalidOrigin("invalid signed HTTPS transfer URL"))
}

pub(crate) fn parse_owner_bearer(token: &str) -> DesktopResult<HeaderValue> {
    validate_owner_token("access", token)?;
    let mut header = HeaderValue::from_str(&format!("Bearer {token}"))
        .map_err(|_| DesktopError::KeyStore("invalid owner access token format"))?;
    header.set_sensitive(true);
    Ok(header)
}
