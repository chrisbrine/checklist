//! Private TLS browser-owner bridge forwarding full owner commands, reads, and
//! uploads into the native router inside a kernel-verified browser-owner scope (CL-1034).

use super::{BrowserApi, harden};
use axum::{
    body::{Body, to_bytes},
    extract::Request,
    http::{HeaderValue, Method, StatusCode, header, request::Parts},
    response::Response,
};
use checklist_domain::{
    browser_write::{
        BrowserAction, CHALLENGE_PATH, ProofKind, WriteInput, canonical_command_id,
        command_body_limit, command_method, fallback_owner_error_code, owner_http_write_method,
    },
    json_input,
};
use checklist_store_core::{AuthError, Error, VerifiedBrowserOwner, with_verified_browser_owner};
use checklist_store_runtime::identity::BrowserRequest;
use serde_json::{Map, Value, json};
use std::future::Future;

const PRIVATE_OVERHEAD: usize = 4096;
const MAX_REPLY_BYTES: usize = 4 * 1024 * 1024;
const FORBIDDEN_FIELDS: &[&str] = &["claim_token", "owner_proof", "signature", "signed_envelope"];

pub fn delegates_to_native(method: &Method, path: &str) -> bool {
    !(*method == Method::POST && (path == CHALLENGE_PATH || BrowserAction::path(path).is_some()))
}

pub async fn dispatch_owner_native<F, Fut>(
    api: &BrowserApi,
    request: Request,
    forward: F,
) -> Response
where
    F: FnOnce(Request) -> Fut,
    Fut: Future<Output = Response>,
{
    let (parts, body) = request.into_parts();
    let extensions = parts.extensions.clone();
    handle(api, parts, body, forward)
        .await
        .unwrap_or_else(|error| api.reject_error(&extensions, error))
}

async fn handle<F, Fut>(
    api: &BrowserApi,
    parts: Parts,
    body: Body,
    forward: F,
) -> Result<Response, AuthError>
where
    F: FnOnce(Request) -> Fut,
    Fut: Future<Output = Response>,
{
    let reader = api.reader(&parts.headers).map_err(|error| {
        if matches!(error, AuthError::Unauthenticated)
            && parts.headers.contains_key("authorization")
        {
            Error::OwnerProofRefused.into()
        } else {
            error
        }
    })?;
    let verified = VerifiedBrowserOwner {
        login: reader.login.clone(),
        origin: reader.origin.clone(),
        session: reader.session.clone(),
    };
    if parts.method == Method::GET {
        let mut parts = parts;
        rewrite_project_selector(&mut parts)?;
        let response =
            with_verified_browser_owner(verified, forward(Request::from_parts(parts, body))).await;
        return Ok(harden(response));
    }
    let mut parts = parts;
    rewrite_project_selector(&mut parts)?;
    dispatch_post(api, &reader, verified, parts, body, forward).await
}

async fn dispatch_post<F, Fut>(
    api: &BrowserApi,
    reader: &BrowserRequest,
    verified: VerifiedBrowserOwner,
    parts: Parts,
    body: Body,
    forward: F,
) -> Result<Response, AuthError>
where
    F: FnOnce(Request) -> Fut,
    Fut: Future<Output = Response>,
{
    let path = parts.uri.path().to_owned();
    let (write_method, is_command) = if let Some(method) = command_method(&path) {
        (method, true)
    } else if let Some((method, _)) = owner_http_write_method(&path) {
        (method, false)
    } else {
        return Err(Error::Unauthorized.into());
    };
    if parts.uri.query().is_some()
        || parts
            .headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            != Some("application/json")
    {
        return Err(Error::InvalidInput.into());
    }
    let bytes = to_bytes(body, command_body_limit(write_method) + PRIVATE_OVERHEAD)
        .await
        .map_err(|_| Error::ResultTooLarge)?;
    let issuer_id = api.verify_browser_owner_issuer(reader).await?;
    if write_method == "upload_reissue" {
        let forwarded = Request::from_parts(parts, Body::from(bytes));
        let response = with_verified_browser_owner(verified, forward(forwarded)).await;
        return Ok(harden(response));
    }
    let post = ForwardPost {
        parts,
        bytes: &bytes,
        issuer_id: &issuer_id,
        is_command,
    };
    forward_signed_post(api, verified, post, forward).await
}

struct ForwardPost<'a> {
    parts: Parts,
    bytes: &'a [u8],
    issuer_id: &'a str,
    is_command: bool,
}

async fn forward_signed_post<F, Fut>(
    api: &BrowserApi,
    verified: VerifiedBrowserOwner,
    mut post: ForwardPost<'_>,
    forward: F,
) -> Result<Response, AuthError>
where
    F: FnOnce(Request) -> Fut,
    Fut: Future<Output = Response>,
{
    let wire: WriteInput =
        json_input::decode_unique(post.bytes).map_err(|_| Error::InvalidInput)?;
    let command_id = wire
        .command_id
        .filter(|id| canonical_command_id(id))
        .ok_or(Error::InvalidInput)?;
    let Value::Object(mut args) = wire.args else {
        return Err(Error::InvalidInput.into());
    };
    if post.is_command
        && let Some(project_id) = wire.project_id
    {
        args.entry("project_id")
            .or_insert(Value::String(project_id));
    }
    let native_body = serde_json::to_vec(&Value::Object(args)).map_err(|_| Error::InvalidInput)?;
    post.parts.headers.insert(
        header::CONTENT_LENGTH,
        HeaderValue::from_str(&native_body.len().to_string()).map_err(|_| Error::InvalidInput)?,
    );
    post.parts.headers.insert(
        "checklist-command-id",
        HeaderValue::from_str(&command_id).map_err(|_| Error::InvalidInput)?,
    );
    post.parts.headers.insert(
        "checklist-device-id",
        HeaderValue::from_str(post.issuer_id).map_err(|_| Error::Conflict)?,
    );
    post.parts
        .extensions
        .remove::<std::sync::Arc<crate::base::framing::JsonFrame>>();
    let extensions = post.parts.extensions.clone();
    let forwarded = Request::from_parts(post.parts, Body::from(native_body));
    let response = with_verified_browser_owner(verified, forward(forwarded)).await;
    wrap_receipt(api, &extensions, &command_id, response).await
}

async fn wrap_receipt(
    api: &BrowserApi,
    extensions: &axum::http::Extensions,
    command_id: &str,
    response: Response,
) -> Result<Response, AuthError> {
    let status = response.status();
    let raw = to_bytes(response.into_body(), MAX_REPLY_BYTES)
        .await
        .map_err(|_| Error::ResultTooLarge)?;
    if !status.is_success() {
        let code = serde_json::from_slice::<Value>(&raw)
            .ok()
            .and_then(|v| v["error"]["code"].as_str().map(str::to_owned))
            .unwrap_or_else(|| fallback_owner_error_code(status.as_u16()).to_owned());
        return Ok(api.owner_json(
            extensions,
            status,
            &json!({"error":{"code":code,"details":{}}}),
        ));
    }
    let parsed: Value = serde_json::from_slice(&raw).unwrap_or_else(|_| json!({}));
    let outcome = match parsed.get("command_outcome").and_then(Value::as_str) {
        Some("accepted" | "queued") => "queued",
        Some("running") => "running",
        _ => "succeeded",
    };
    let mut data = parsed.get("data").cloned().unwrap_or(parsed);
    strip_forbidden(&mut data, 0);
    let result = if data.is_object() {
        data
    } else {
        let mut map = Map::new();
        map.insert("value".into(), data);
        Value::Object(map)
    };
    let receipt = json!({
        "command_id": command_id,
        "status": outcome,
        "proof_kind": ProofKind::BrowserAutheliaSession,
        "result": result,
    });
    Ok(api.owner_json(extensions, StatusCode::OK, &receipt))
}

fn strip_forbidden(value: &mut Value, depth: usize) {
    if depth > 16 {
        return;
    }
    match value {
        Value::Object(map) => {
            map.retain(|key, _| !FORBIDDEN_FIELDS.contains(&key.as_str()));
            for val in map.values_mut() {
                strip_forbidden(val, depth + 1);
            }
        }
        Value::Array(items) => {
            for item in items {
                strip_forbidden(item, depth + 1);
            }
        }
        _ => {}
    }
}

fn rewrite_project_selector(parts: &mut Parts) -> Result<(), Error> {
    let path = parts.uri.path();
    let Some(rest) = path.strip_prefix("/v1/projects/") else {
        return Ok(());
    };
    let (seg, tail) = rest.split_once('/').unwrap_or((rest, ""));
    if !seg.starts_with("p1_") {
        return Ok(());
    }
    let decoded = checklist_domain::browser_selector::decode(seg).ok_or(Error::InvalidInput)?;
    let mut encoded = String::with_capacity(decoded.len());
    for byte in decoded.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    let mut next = if tail.is_empty() {
        format!("/v1/projects/{encoded}")
    } else {
        format!("/v1/projects/{encoded}/{tail}")
    };
    if let Some(query) = parts.uri.query() {
        next.push('?');
        next.push_str(query);
    }
    parts.uri = next.parse().map_err(|_| Error::InvalidInput)?;
    Ok(())
}
