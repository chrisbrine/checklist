//! Browser owner staged upload proxy (`PUT /v1/web/projects/{selector}/uploads/{upload_id}`).
use super::{BAD_GATEWAY, FULL, OBJECT_AUTHORITY, TOTAL, UNAVAILABLE, failure, signed};
use crate::{
    admission,
    proxy::{Gateway, Receipt, owner::read_bounded_body, typed_response},
    sessions::Session,
    wire,
};
use axum::{
    body::Body,
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header, request::Parts},
    response::Response,
};
use checklist_domain::{browser_media::sha256_valid, browser_selector};
use reqwest::Url;
use serde_json::{Value, json};
use std::{collections::{BTreeMap, VecDeque}, sync::Mutex, time::Duration};
use subtle::ConstantTimeEq;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use tokio::time::{Instant, timeout_at};

const MAX_PENDING_UPLOADS: usize = 32;
const MAX_BROWSER_UPLOAD_BYTES: u64 = 64 * 1024 * 1024;
const BUCKET: &str = "checklist-managed";
const PUT_HEADERS: &str = "content-length;host;x-amz-checksum-sha256;x-checklist-grant";

#[derive(Default)]
pub(in crate::proxy) struct PendingUploads(Mutex<VecDeque<PendingUpload>>);

pub(in crate::proxy) struct PendingUpload {
    session_id: String, project_id: String, upload_id: String, token: String,
    url: Url, headers: HeaderMap, content_length: u64, expires: Instant,
}

impl PendingUploads {
    pub(in crate::proxy) fn register(
        &self, session_id: &str, project_id: &str, upload_id: &str, raw: &Value,
    ) -> Result<Value, StatusCode> {
        let (url, headers, content_length, expires_at, expires) = validate_put(upload_id, raw)?;
        let token = wire::random::<32>().map_err(|_| UNAVAILABLE)?;
        let selector = browser_selector::encode(project_id).ok_or(BAD_GATEWAY)?;
        let mut queue = self.0.lock().expect("pending uploads lock");
        let now = Instant::now();
        queue.retain(|e| e.expires > now);
        if queue.len() >= MAX_PENDING_UPLOADS { return Err(FULL); }
        queue.push_back(PendingUpload {
            session_id: session_id.to_owned(), project_id: project_id.to_owned(),
            upload_id: upload_id.to_owned(), token: token.clone(), url, headers, content_length, expires,
        });
        Ok(json!({
            "method": "PUT", "path": format!("/v1/web/projects/{selector}/uploads/{upload_id}"),
            "upload_token": token, "expires_at": expires_at, "size": content_length,
        }))
    }

    pub(in crate::proxy) fn take(
        &self, session_id: &str, project_id: &str, upload_id: &str, token: &str,
    ) -> Result<PendingUpload, StatusCode> {
        let mut queue = self.0.lock().expect("pending uploads lock");
        let now = Instant::now();
        queue.retain(|e| e.expires > now);
        let pos = queue.iter().position(|e| {
            e.session_id == session_id && e.project_id == project_id && e.upload_id == upload_id
                && bool::from(e.token.as_bytes().ct_eq(token.as_bytes()))
        }).ok_or(StatusCode::FORBIDDEN)?;
        queue.remove(pos).ok_or(StatusCode::FORBIDDEN)
    }
}

pub(in crate::proxy) fn rewrite_upload_transfer(
    media: Option<&super::Proxy>, session: &Session, project_id: &str, data: &mut Value,
) -> Result<(), StatusCode> {
    let Some(obj) = data.as_object_mut() else { return Ok(()); };
    let Some(raw) = obj.remove("transfer") else { return Ok(()); };
    let Some(media) = media else { return Ok(()); };
    let upload_id = obj.get("upload_id").and_then(Value::as_str)
        .filter(|id| checklist_domain::browser_write::canonical_command_id(id)).ok_or(BAD_GATEWAY)?;
    obj.insert("transfer".into(), media.uploads.register(&session.upstream_id, project_id, upload_id, &raw)?);
    Ok(())
}

impl Gateway {
    pub(in crate::proxy) async fn serve_upload_put(
        &self, parts: &Parts, body: Body, selector: &str, upload_id: &str, receipt: &mut Receipt,
    ) -> Result<Response, StatusCode> {
        let media = self.media.as_ref().ok_or(UNAVAILABLE)?;
        let (session, pending) = self.admit_upload_put(parts, media, selector, upload_id, receipt)?;
        let _charge = media.charge(pending.content_length, None)?;
        let limit = usize::try_from(pending.content_length).map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?;
        let bytes = read_bounded_body(body, limit).await?;
        if bytes.len() != limit { return Err(StatusCode::BAD_REQUEST); }
        let deadline = (receipt.started + TOTAL).min(session.expiry()).min(pending.expires);
        let reply = self.await_staged_put(&media.client, pending, bytes, &session, deadline).await?;
        finish_upload_put(reply, upload_id, &session, receipt)
    }

    fn admit_upload_put(
        &self, parts: &Parts, media: &super::Proxy, selector: &str, upload_id: &str, receipt: &mut Receipt,
    ) -> Result<(std::sync::Arc<Session>, PendingUpload), StatusCode> {
        let token = admission::owner_upload_put(&parts.headers, &self.config)?;
        receipt.caller = admission::Caller::Owner.label();
        if parts.uri.query().is_some() { return Err(StatusCode::BAD_REQUEST); }
        let cookie = admission::session_cookie(&parts.headers)?;
        let session = self.sessions.get(cookie, &self.config.expected_login, false)?;
        admission::require_csrf(&parts.headers, &session.csrf)?;
        let session = self.sessions.get(cookie, &self.config.expected_login, true)?;
        let project_id = browser_selector::decode(selector).ok_or(StatusCode::BAD_REQUEST)?;
        let pending = media.uploads.take(&session.upstream_id, &project_id, upload_id, token)?;
        Ok((session, pending))
    }

    async fn await_staged_put(
        &self, client: &reqwest::Client, p: PendingUpload, bytes: Vec<u8>, session: &Session, deadline: Instant,
    ) -> Result<(StatusCode, u64), StatusCode> {
        tokio::select! {
            biased;
            _ = self.stopping.cancelled() => Err(UNAVAILABLE),
            _ = session.revoked.cancelled() => Err(StatusCode::UNAUTHORIZED),
            _result = timeout_at(deadline, send_staged_put(client, p, bytes)) => {
                _result.map_err(|_| StatusCode::GATEWAY_TIMEOUT)?
            }
        }
    }
}

async fn send_staged_put(client: &reqwest::Client, p: PendingUpload, bytes: Vec<u8>) -> Result<(StatusCode, u64), StatusCode> {
    let mut req = client.put(p.url).header(header::CONNECTION, "close");
    for (name, value) in &p.headers { req = req.header(name, value); }
    Ok((req.body(bytes).send().await.map_err(|_| BAD_GATEWAY)?.status(), p.content_length))
}

fn finish_upload_put(
    (status, bytes): (StatusCode, u64), upload_id: &str, session: &Session, receipt: &mut Receipt,
) -> Result<Response, StatusCode> {
    if matches!(status, StatusCode::OK | StatusCode::CREATED | StatusCode::NO_CONTENT) {
        let out = json!({"data":{"upload_id":upload_id,"uploaded":true,"bytes":bytes}}).to_string();
        receipt.bytes = out.len();
        return Ok(typed_response("application/json", Body::from(out), false));
    }
    match status {
        StatusCode::UNAUTHORIZED => Err(failure(session, status)),
        StatusCode::BAD_REQUEST | StatusCode::FORBIDDEN | StatusCode::CONFLICT | StatusCode::PAYLOAD_TOO_LARGE => Err(status),
        _ => Err(BAD_GATEWAY),
    }
}

fn validate_put(upload_id: &str, raw: &Value) -> Result<(Url, HeaderMap, u64, String, Instant), StatusCode> {
    let raw_url = raw.get("url").and_then(Value::as_str).ok_or(BAD_GATEWAY)?;
    let expires_at = raw.get("expires_at").and_then(Value::as_str).ok_or(BAD_GATEWAY)?;
    let raw_headers = raw.get("headers").and_then(Value::as_object).ok_or(BAD_GATEWAY)?;
    let url = validate_put_url(upload_id, raw_url)?;
    let (headers, len) = validate_put_headers(raw_headers)?;
    let exp = OffsetDateTime::parse(expires_at, &Rfc3339).map_err(|_| BAD_GATEWAY)?;
    let ms = (exp - OffsetDateTime::now_utc()).whole_milliseconds();
    if !(1..=305_000).contains(&ms) { return Err(BAD_GATEWAY); }
    Ok((url, headers, len, expires_at.to_owned(), Instant::now() + Duration::from_millis(ms as u64)))
}

fn validate_put_url(upload_id: &str, raw_url: &str) -> Result<Url, StatusCode> {
    let prefix = format!("https://{OBJECT_AUTHORITY}/{BUCKET}/staging/{upload_id}/");
    if !raw_url.starts_with(&prefix) || raw_url.len() > 8192 { return Err(BAD_GATEWAY); }
    let url = Url::parse(raw_url).map_err(|_| BAD_GATEWAY)?;
    let seg: Vec<_> = url.path().split('/').collect();
    let valid_path = url.as_str() == raw_url && url.fragment().is_none()
        && url.username().is_empty() && url.password().is_none()
        && matches!(seg.as_slice(), ["", BUCKET, "staging", id, name] if *id == upload_id && signed::valid_segment(name));
    if !valid_path || !valid_put_query(&url) { return Err(BAD_GATEWAY); }
    Ok(url)
}

fn valid_put_query(url: &Url) -> bool {
    let Some(raw) = url.query() else { return false; };
    if !raw.split('&').all(valid_query_key) { return false; }
    let mut fields = BTreeMap::new();
    for (k, v) in url.query_pairs() {
        if fields.insert(k.into_owned(), v.into_owned()).is_some() { return false; }
    }
    valid_sigv4_fields(&fields)
}

fn valid_query_key(item: &str) -> bool {
    item.split_once('=').is_some_and(|(n, _)| n.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
}

fn valid_sigv4_fields(fields: &BTreeMap<String, String>) -> bool {
    let f = |k| fields.get(k).map(String::as_str);
    let op = f("x-id");
    fields.len() == 6 + usize::from(op.is_some())
        && matches!(op, None | Some("PutObject"))
        && f("X-Amz-Algorithm") == Some("AWS4-HMAC-SHA256")
        && f("X-Amz-Credential").is_some_and(|v| v.ends_with("/s3/aws4_request"))
        && f("X-Amz-Date").is_some_and(|v| v.len() == 16 && v.ends_with('Z'))
        && f("X-Amz-Expires").and_then(|v| v.parse::<u64>().ok()).is_some_and(|v| (1..=300).contains(&v))
        && f("X-Amz-SignedHeaders") == Some(PUT_HEADERS)
        && f("X-Amz-Signature").is_some_and(sha256_valid)
}

fn validate_put_headers(raw: &serde_json::Map<String, Value>) -> Result<(HeaderMap, u64), StatusCode> {
    if raw.len() != 3 { return Err(BAD_GATEWAY); }
    let mut out = HeaderMap::new();
    for key in ["content-length", "x-amz-checksum-sha256", "x-checklist-grant"] {
        let mut hv = HeaderValue::from_str(raw.get(key).and_then(Value::as_str).ok_or(BAD_GATEWAY)?).map_err(|_| BAD_GATEWAY)?;
        if key == "x-checklist-grant" { hv.set_sensitive(true); }
        out.insert(HeaderName::from_static(key), hv);
    }
    let len = raw["content-length"].as_str().and_then(|v| v.parse::<u64>().ok())
        .filter(|len| *len <= MAX_BROWSER_UPLOAD_BYTES).ok_or(StatusCode::PAYLOAD_TOO_LARGE)?;
    Ok((out, len))
}

pub(super) fn response_bytes(response: &Response) -> usize {
    response.headers().get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok()).and_then(|t| t.parse().ok()).unwrap_or(0)
}
