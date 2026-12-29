//! Owner-only read/write/upload admission helpers for the browser gateway (CL-1034).
use super::{Caller, FORBIDDEN, ReadRequest, Route, fetch_json, session_cookie, singleton, verified_peer};
use crate::{browser_protocol::{ReadPath, TARGET_BYTES}, config::Config};
use axum::http::{HeaderMap, StatusCode, Uri};
use checklist_domain::browser_write::{browser_upload_put, command_method, is_owner_read_path, owner_http_write_method};

const OWNER_READ_LIMIT: usize = 4 * 1024 * 1024;
const MAX_UPLOAD_TOKEN_BYTES: usize = 2048;

pub(crate) fn owner_write(headers: &HeaderMap, config: &Config) -> Result<(), StatusCode> {
    if !config.allow_owner_writes { return Err(FORBIDDEN); }
    verified_peer(headers, config)?;
    fetch_json(headers)?;
    if singleton(headers, "origin")? != Some(config.expected_browser_origin.as_str())
        || singleton(headers, "content-type")? != Some("application/json")
    { return Err(FORBIDDEN); }
    Ok(())
}

pub(crate) fn target_valid(uri: &Uri) -> bool {
    let path = uri.path();
    uri.path_and_query().is_some_and(|t| t.as_str().len() <= TARGET_BYTES)
        && uri.scheme().is_none()
        && uri.authority().is_none()
        && !path.contains('\\')
        && (!path.contains('%') || allows_percent_encoded_path(path))
        && (path == "/" || path.split('/').skip(1).all(|s| !matches!(s, "" | "." | "..")))
}

fn allows_percent_encoded_path(path: &str) -> bool {
    ReadPath::recognize(path).is_some()
        || path.starts_with("/v1/web/projects/")
        || is_owner_read_path(path)
        || command_method(path).is_some()
        || owner_http_write_method(path).is_some()
        || browser_upload_put(path).is_some()
}

pub(super) fn has_override(headers: &HeaderMap) -> bool {
    ["x-http-method-override", "x-http-method", "x-method-override", "method-override", "transfer-encoding", "upgrade"]
        .iter().any(|name| headers.contains_key(*name))
}

pub(super) fn owner_read_request<'a>(
    route: Route, caller: Caller, login: &'a str, uri: &'a Uri, headers: &'a HeaderMap, config: &Config,
) -> Result<ReadRequest<'a>, StatusCode> {
    if caller != Caller::Owner || !config.allow_owner_writes { return Err(FORBIDDEN); }
    Ok(ReadRequest {
        route, caller, login, path: uri.path(), query: owner_read_query(uri.query())?,
        cookie: session_cookie(headers)?, last_event_id: None, validator: None,
        byte_limit: OWNER_READ_LIMIT, received_text: false,
    })
}

fn owner_read_query(query: Option<&str>) -> Result<Vec<(String, String)>, StatusCode> {
    let Some(raw) = query else { return Ok(Vec::new()); };
    if raw.len() > 4096 || raw.bytes().any(|b| b < 0x20 || b == 0x7f) { return Err(StatusCode::BAD_REQUEST); }
    let mut pairs = Vec::new();
    for item in raw.split('&') {
        if item.is_empty() { return Err(StatusCode::BAD_REQUEST); }
        let (k, v) = item.split_once('=').unwrap_or((item, ""));
        if k.is_empty() || k.len() > 128 || pairs.len() >= 32 { return Err(StatusCode::BAD_REQUEST); }
        pairs.push((k.to_owned(), v.to_owned()));
    }
    Ok(pairs)
}

pub(crate) fn owner_upload_put<'a>(headers: &'a HeaderMap, config: &Config) -> Result<&'a str, StatusCode> {
    if !config.allow_owner_writes { return Err(FORBIDDEN); }
    verified_peer(headers, config)?;
    if !upload_fetch_ok(headers, &config.expected_browser_origin)? { return Err(FORBIDDEN); }
    let token = singleton(headers, "x-checklist-upload-token")?
        .filter(|t| valid_upload_token(t))
        .ok_or(FORBIDDEN)?;
    if let Some(ct) = singleton(headers, "content-type")? && !valid_upload_content_type(ct) {
        return Err(FORBIDDEN);
    }
    Ok(token)
}

fn upload_fetch_ok(headers: &HeaderMap, origin: &str) -> Result<bool, StatusCode> {
    Ok(singleton(headers, "sec-fetch-mode")? == Some("cors")
        && singleton(headers, "sec-fetch-dest")? == Some("empty")
        && singleton(headers, "origin")? == Some(origin))
}

fn valid_upload_token(token: &str) -> bool {
    (1..=MAX_UPLOAD_TOKEN_BYTES).contains(&token.len()) && token.bytes().all(|b| b.is_ascii_graphic())
}

fn valid_upload_content_type(ct: &str) -> bool {
    (1..=256).contains(&ct.len()) && ct.bytes().all(|b| (0x20..=0x7e).contains(&b))
}
