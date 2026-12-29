//! Private TLS browser-owner bridge forwarding full owner commands, reads, and
//! uploads into the native router inside a kernel-verified browser-owner scope (CL-1034).

use super::{
    BrowserApi, claim_vault, harden,
    owner_native_helpers::{normalize_reissue_body, rewrite_project_selector},
};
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
use checklist_store_core::{
    AuthError, Error, VerifiedBrowserOwner, with_browser_claim_token, with_verified_browser_owner,
};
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
        let token = claim_vault::lookup_validate_query(
            &api.claim_vault, &reader.session, parts.uri.path(), parts.uri.query(),
        );
        let response = run_with_context(verified, token, forward(Request::from_parts(parts, body))).await;
        return Ok(harden(response));
    }
    let mut parts = parts;
    let raw_path = parts.uri.path().to_owned();
    let (write_method, is_command) = if let Some(method) = command_method(&raw_path) {
        (method, true)
    } else if let Some((method, _)) = owner_http_write_method(&raw_path) {
        (method, false)
    } else {
        return Err(Error::Unauthorized.into());
    };
    rewrite_project_selector(&mut parts)?;
    dispatch_post(api, &reader, verified, (parts, body), (write_method, is_command), forward).await
}

async fn dispatch_post<F, Fut>(
    api: &BrowserApi,
    reader: &BrowserRequest,
    verified: VerifiedBrowserOwner,
    (mut parts, body): (Parts, Body),
    (write_method, is_command): (&str, bool),
    forward: F,
) -> Result<Response, AuthError>
where
    F: FnOnce(Request) -> Fut,
    Fut: Future<Output = Response>,
{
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
        let payload = normalize_reissue_body(&mut parts, &bytes)?;
        let forwarded = Request::from_parts(parts, Body::from(payload));
        let response = with_verified_browser_owner(verified, forward(forwarded)).await;
        return Ok(harden(response));
    }
    let post = ForwardPost {
        parts, bytes: &bytes, issuer_id: &issuer_id, method: write_method, is_command,
    };
    forward_signed_post(api, verified, post, forward).await
}

struct ForwardPost<'a> {
    parts: Parts,
    bytes: &'a [u8],
    issuer_id: &'a str,
    method: &'a str,
    is_command: bool,
}

struct VaultCtx<'a> {
    session: &'a str,
    method: &'a str,
    project: Option<&'a str>,
    attempt: Option<&'a str>,
}

async fn run_with_context<F: Future<Output = Response>>(
    verified: VerifiedBrowserOwner,
    claim_token: Option<String>,
    fut: F,
) -> Response {
    with_verified_browser_owner(verified, with_browser_claim_token(claim_token, fut)).await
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
    let wire: WriteInput = json_input::decode_unique(post.bytes).map_err(|_| Error::InvalidInput)?;
    let command_id = wire.command_id.filter(|id| canonical_command_id(id)).ok_or(Error::InvalidInput)?;
    let Value::Object(mut args) = wire.args else { return Err(Error::InvalidInput.into()); };
    if post.is_command && let Some(project_id) = wire.project_id.clone() {
        args.entry("project_id").or_insert(Value::String(project_id));
    }
    let vault_project = args.get("project_id").and_then(Value::as_str).map(str::to_owned).or(wire.project_id);
    let args_value = Value::Object(args);
    let target_attempt = claim_vault::target_attempt_id(&args_value).map(str::to_owned);
    let vaulted = target_attempt
        .as_deref()
        .and_then(|att| vault_project.as_deref().and_then(|p| api.claim_vault.get(&verified.session, p, att)));
    let native_body = serde_json::to_vec(&args_value).map_err(|_| Error::InvalidInput)?;
    set_signed_headers(&mut post.parts, native_body.len(), &command_id, post.issuer_id)?;
    let extensions = post.parts.extensions.clone();
    let session = verified.session.clone();
    let response = run_with_context(verified, vaulted, forward(Request::from_parts(post.parts, Body::from(native_body)))).await;
    let vault = VaultCtx {
        session: &session, method: post.method, project: vault_project.as_deref(), attempt: target_attempt.as_deref(),
    };
    wrap_receipt(api, &extensions, &command_id, &vault, response).await
}

fn set_signed_headers(parts: &mut Parts, body_len: usize, command_id: &str, issuer_id: &str) -> Result<(), Error> {
    parts.headers.insert(header::CONTENT_LENGTH, HeaderValue::from_str(&body_len.to_string()).map_err(|_| Error::InvalidInput)?);
    parts.headers.insert("checklist-command-id", HeaderValue::from_str(command_id).map_err(|_| Error::InvalidInput)?);
    parts.headers.insert("checklist-device-id", HeaderValue::from_str(issuer_id).map_err(|_| Error::Conflict)?);
    parts.extensions.remove::<std::sync::Arc<crate::base::framing::JsonFrame>>();
    Ok(())
}

async fn wrap_receipt(
    api: &BrowserApi,
    extensions: &axum::http::Extensions,
    command_id: &str,
    vault: &VaultCtx<'_>,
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
    api.claim_vault.capture_from_reply(vault.session, vault.project, &data);
    if ends_claim(vault.method)
        && let (Some(project), Some(attempt)) = (vault.project, vault.attempt)
    {
        api.claim_vault.remove(vault.session, project, attempt);
    }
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

fn ends_claim(method: &str) -> bool {
    matches!(
        method,
        "work_release" | "work_submit" | "review_record" | "review_draft_submit"
            | "batch_release" | "batch_submit" | "batch_review_record"
    )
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
