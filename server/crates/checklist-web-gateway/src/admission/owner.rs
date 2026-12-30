//! Owner-only read/write/upload admission helpers for the browser gateway (CL-1034).
use super::{
    Caller, FORBIDDEN, ReadRequest, Route, fetch_json, session_cookie, singleton, verified_peer,
};
use crate::config::Config;
use axum::http::{HeaderMap, StatusCode, Uri};
use checklist_domain::{
    browser_write::{
        browser_upload_put, command_method, decode_form_query, is_owner_read_path,
        owner_http_write_method,
    },
    gateway_metrics::{
        OVERRIDE_HEADERS, valid_gateway_target_path, valid_upload_content_type, valid_upload_token,
    },
};

const OWNER_READ_LIMIT: usize = 4 * 1024 * 1024;

pub(crate) fn owner_write(headers: &HeaderMap, config: &Config) -> Result<(), StatusCode> {
    if !config.allow_owner_writes {
        return Err(FORBIDDEN);
    }
    verified_peer(headers, config)?;
    fetch_json(headers)?;
    if singleton(headers, "origin")? != Some(config.expected_browser_origin.as_str())
        || singleton(headers, "content-type")? != Some("application/json")
    {
        return Err(FORBIDDEN);
    }
    Ok(())
}

pub(crate) fn target_valid(uri: &Uri) -> bool {
    uri.scheme().is_none()
        && uri.authority().is_none()
        && uri.path_and_query().is_some_and(|t| {
            valid_gateway_target_path(uri.path(), t.as_str().len(), |p| {
                is_owner_read_path(p)
                    || command_method(p).is_some()
                    || owner_http_write_method(p).is_some()
                    || browser_upload_put(p).is_some()
            })
        })
}

pub(super) fn has_override(headers: &HeaderMap) -> bool {
    OVERRIDE_HEADERS.iter().any(|n| headers.contains_key(*n))
}

pub(super) fn owner_read_request<'a>(
    route: Route,
    caller: Caller,
    login: &'a str,
    uri: &'a Uri,
    headers: &'a HeaderMap,
    config: &Config,
) -> Result<ReadRequest<'a>, StatusCode> {
    if caller != Caller::Owner || !config.allow_owner_writes {
        return Err(FORBIDDEN);
    }
    let query = decode_form_query(uri.query()).ok_or(StatusCode::BAD_REQUEST)?;
    Ok(ReadRequest {
        route,
        caller,
        login,
        path: uri.path(),
        query,
        cookie: session_cookie(headers)?,
        last_event_id: None,
        validator: None,
        byte_limit: OWNER_READ_LIMIT,
        received_text: false,
    })
}

pub(crate) fn owner_upload_put<'a>(
    headers: &'a HeaderMap,
    config: &Config,
) -> Result<&'a str, StatusCode> {
    if !config.allow_owner_writes {
        return Err(FORBIDDEN);
    }
    verified_peer(headers, config)?;
    if !upload_fetch_ok(headers, &config.expected_browser_origin)? {
        return Err(FORBIDDEN);
    }
    let token = singleton(headers, "x-checklist-upload-token")?
        .filter(|t| valid_upload_token(t))
        .ok_or(FORBIDDEN)?;
    if let Some(ct) = singleton(headers, "content-type")?
        && !valid_upload_content_type(ct)
    {
        return Err(FORBIDDEN);
    }
    Ok(token)
}

fn upload_fetch_ok(headers: &HeaderMap, origin: &str) -> Result<bool, StatusCode> {
    Ok(singleton(headers, "sec-fetch-mode")? == Some("cors")
        && singleton(headers, "sec-fetch-dest")? == Some("empty")
        && singleton(headers, "origin")? == Some(origin))
}
