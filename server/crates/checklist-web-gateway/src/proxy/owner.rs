use super::*;
use crate::{identity::OwnerChallenge, wire};
use axum::body::HttpBody;
use checklist_domain::{
    browser_selector::identifier_valid,
    browser_write::{
        CHALLENGE_PATH, CommandReceipt, WriteInput, browser_upload_put, canonical_command_id,
        command_body_limit, command_method, fallback_owner_error_code, owner_http_write_method,
    },
};
use futures_util::StreamExt;
use serde::Deserialize;
use serde_json::json;

struct OwnerTarget<'a> {
    path: &'a str,
    method: &'a str,
    project: Option<&'a str>,
}

impl Gateway {
    pub(super) async fn try_owner_mutation(
        &self, request: &Parts, body: &mut Body, receipt: &mut Receipt,
    ) -> Option<Result<Response, StatusCode>> {
        if request.method == Method::PUT
            && let Some((selector, upload_id)) = browser_upload_put(request.uri.path())
        {
            receipt.route = "owner-upload";
            let taken = std::mem::replace(body, Body::empty());
            return Some(self.serve_upload_put(request, taken, selector, upload_id, receipt).await);
        }
        if request.method != Method::POST {
            return None;
        }
        let (method, project) = command_method(request.uri.path())
            .map(|m| (m, None))
            .or_else(|| owner_http_write_method(request.uri.path()))?;
        receipt.route = "owner-write";
        let taken = std::mem::replace(body, Body::empty());
        Some(Ok(self.owner_write(request, taken, method, project, receipt).await))
    }

    pub(super) async fn owner_write(
        &self, request: &Parts, body: Body, method: &str, path_project: Option<&str>, receipt: &mut Receipt,
    ) -> Response {
        let target = OwnerTarget { path: request.uri.path(), method, project: path_project };
        self.handle_owner_write(request, body, target, receipt)
            .await
            .unwrap_or_else(|status| error_response(status, local_error(status), receipt))
    }

    async fn handle_owner_write(
        &self, request: &Parts, body: Body, target: OwnerTarget<'_>, receipt: &mut Receipt,
    ) -> Result<Response, StatusCode> {
        admission::owner_write(&request.headers, &self.config)?;
        receipt.caller = admission::Caller::Owner.label();
        if request.uri.query().is_some() {
            return Err(StatusCode::BAD_REQUEST);
        }
        let cookie = admission::session_cookie(&request.headers)?;
        let session = self.sessions.get(cookie, &self.config.expected_login, false)?;
        admission::require_csrf(&request.headers, &session.csrf)?;
        let session = self.sessions.get(cookie, &self.config.expected_login, true)?;
        let decoded = resolve_path_project(target.project)?;
        let resolved = OwnerTarget { path: target.path, method: target.method, project: decoded.as_deref() };
        self.session_call(&session, self.run_owner_write(body, resolved, &session, receipt)).await
    }

    async fn run_owner_write(
        &self, body: Body, target: OwnerTarget<'_>, session: &Session, receipt: &mut Receipt,
    ) -> Result<Response, StatusCode> {
        if target.method == "upload_reissue" {
            let bytes = read_bounded_body(body, command_body_limit(target.method)).await?;
            return self.forward_raw_owner_post(target, bytes, session, receipt).await;
        }
        let input = parse_body(body, target.method, target.project).await?;
        self.submit_owner(target.path, input, target.method, session, receipt).await
    }

    async fn forward_raw_owner_post(
        &self, target: OwnerTarget<'_>, bytes: Vec<u8>, session: &Session, receipt: &mut Receipt,
    ) -> Result<Response, StatusCode> {
        let access = self.access(session).await?;
        let reply = self
            .api
            .browser_request(Method::POST, target.path, &[], &session.upstream_id)
            .bearer_auth(&access.token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(bytes)
            .send()
            .await
            .map_err(|_| BAD_GATEWAY)?;
        let raw = match write_reply(reply, session, 256 * 1024, receipt).await? {
            WriteReply::Error(response) => return Ok(response),
            WriteReply::Ok(bytes) => bytes,
        };
        let mut parsed: serde_json::Value = wire::decode(&raw).map_err(|_| BAD_GATEWAY)?;
        if let (Some(project), Some(data)) = (target.project, parsed.get_mut("data")) {
            super::media::upload::rewrite_upload_transfer(self.media.as_ref(), session, project, data)?;
        }
        let body = serde_json::to_vec(&parsed).map_err(|_| BAD_GATEWAY)?;
        receipt.bytes = body.len();
        Ok(typed_response("application/json", Body::from(body), false))
    }

    async fn submit_owner(
        &self, path: &str, mut input: WriteInput, method: &str, session: &Session, receipt: &mut Receipt,
    ) -> Result<Response, StatusCode> {
        let access = self.access(session).await?;
        let upstream = |p: &str| {
            self.api
                .browser_request(Method::POST, p, &[], &session.upstream_id)
                .bearer_auth(&access.token)
                .header(header::CONTENT_TYPE, "application/json")
        };
        let mut challenge_body = json!({"method": method, "args": input.args});
        if let Some(project_id) = input.project_id.as_ref() {
            challenge_body["project_id"] = json!(project_id);
        }
        if let Some(id) = input.command_id.as_ref() {
            challenge_body["command_id"] = json!(id);
        }
        let reply = upstream(CHALLENGE_PATH).body(challenge_body.to_string()).send().await.map_err(|_| BAD_GATEWAY)?;
        let bytes = match write_reply(reply, session, 8192, receipt).await? {
            WriteReply::Error(response) => return Ok(response),
            WriteReply::Ok(bytes) => bytes,
        };
        let challenge: OwnerChallenge = wire::decode(&bytes).map_err(|_| BAD_GATEWAY)?;
        let signature = self
            .identity
            .sign_owner(&challenge, method, &input, &session.upstream_id)
            .await
            .map_err(|_| BAD_GATEWAY)?;
        input.command_id = Some(challenge.command_id.to_string());
        let body = serde_json::to_string(&input).map_err(|_| BAD_GATEWAY)?;
        let reply = upstream(path)
            .body(body)
            .header("checklist-command-admission", challenge.command_admission)
            .header("checklist-challenge-id", challenge.challenge_id.to_string())
            .header("checklist-signature", signature)
            .send()
            .await
            .map_err(|_| BAD_GATEWAY)?;
        self.finish(reply, &input, method, session, receipt).await
    }

    async fn finish(
        &self, reply: reqwest::Response, input: &WriteInput, method: &str, session: &Session, receipt: &mut Receipt,
    ) -> Result<Response, StatusCode> {
        let bytes = match write_reply(reply, session, 2 * 1024 * 1024, receipt).await? {
            WriteReply::Error(response) => return Ok(response),
            WriteReply::Ok(bytes) => bytes,
        };
        let mut result: CommandReceipt = wire::decode(&bytes).map_err(|_| BAD_GATEWAY)?;
        if !result.matches_method(input.project_id.as_deref(), method)
            || input.command_id.as_deref() != Some(result.command_id.as_str())
        {
            return Err(BAD_GATEWAY);
        }
        if method == "upload_reserve"
            && let (Some(project), Some(data)) = (input.project_id.as_deref(), result.result_mut())
        {
            super::media::upload::rewrite_upload_transfer(self.media.as_ref(), session, project, data)?;
        }
        let body = serde_json::to_vec(&result).map_err(|_| BAD_GATEWAY)?;
        receipt.bytes = body.len();
        Ok(typed_response("application/json", Body::from(body), false))
    }
}

pub(super) async fn read_bounded_body(body: Body, limit: usize) -> Result<Vec<u8>, StatusCode> {
    let hint = body.size_hint().lower();
    if hint > limit as u64 {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    let mut bytes = Vec::with_capacity(usize::try_from(hint).unwrap_or(0).min(limit));
    let mut stream = body.into_data_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| StatusCode::BAD_REQUEST)?;
        if chunk.len() > limit - bytes.len() {
            return Err(StatusCode::PAYLOAD_TOO_LARGE);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn resolve_path_project(path_project: Option<&str>) -> Result<Option<String>, StatusCode> {
    match path_project {
        Some(seg) if seg.starts_with("p1_") => {
            checklist_domain::browser_selector::decode(seg).map(Some).ok_or(StatusCode::BAD_REQUEST)
        }
        Some(seg) => Ok(Some(seg.to_owned())),
        None => Ok(None),
    }
}

async fn parse_body(body: Body, method: &str, path_project: Option<&str>) -> Result<WriteInput, StatusCode> {
    let bytes = read_bounded_body(body, command_body_limit(method)).await?;
    let mut input: WriteInput =
        checklist_domain::json_input::decode_unique(&bytes).map_err(|_| StatusCode::BAD_REQUEST)?;
    if let Some(project) = path_project {
        match input.project_id.as_deref() {
            None => input.project_id = Some(project.to_owned()),
            Some(existing) if existing == project => {}
            Some(_) => return Err(StatusCode::BAD_REQUEST),
        }
    }
    if input.project_id.as_deref().is_some_and(|p| !identifier_valid(p))
        || !input.args.is_object()
        || input.command_id.as_deref().is_some_and(|id| !canonical_command_id(id))
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok(input)
}

enum WriteReply {
    Ok(axum::body::Bytes),
    Error(Response),
}

#[derive(Deserialize)]
struct ErrorEnvelope {
    error: ErrorCode,
}

#[derive(Deserialize)]
struct ErrorCode {
    code: String,
}

async fn write_reply(
    reply: reqwest::Response, session: &Session, limit: usize, receipt: &mut Receipt,
) -> Result<WriteReply, StatusCode> {
    let status = reply.status();
    if status == StatusCode::UNAUTHORIZED {
        session.revoked.cancel();
        return Err(status);
    }
    if !matches!(status.as_u16(), 200 | 400 | 403 | 404 | 409 | 410 | 412 | 413 | 422 | 429) {
        return Err(BAD_GATEWAY);
    }
    if !upstream::content_type(reply.headers(), "application/json") {
        return if status == StatusCode::OK {
            Err(BAD_GATEWAY)
        } else {
            Ok(WriteReply::Error(error_response(status, local_error(status), receipt)))
        };
    }
    let bytes = upstream::read_body(reply, limit).await.map_err(|_| BAD_GATEWAY)?;
    if status == StatusCode::OK {
        return Ok(WriteReply::Ok(bytes));
    }
    let code = wire::decode::<ErrorEnvelope>(&bytes).ok().map(|value| value.error.code);
    let code = code.as_deref().filter(|code| {
        (1..=64).contains(&code.len())
            && code.bytes().all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
    });
    Ok(WriteReply::Error(error_response(status, code.unwrap_or_else(|| local_error(status)), receipt)))
}

fn error_response(status: StatusCode, code: &str, receipt: &mut Receipt) -> Response {
    if status == StatusCode::FORBIDDEN && code == "CAPABILITY_FORBIDDEN" {
        receipt.bytes = super::page::CAPABILITY_FORBIDDEN_BYTES;
        return super::page::capability_forbidden();
    }
    let body = serde_json::to_vec(&json!({"error":{"code":code,"details":{}}}))
        .expect("serializable owner error envelope");
    receipt.bytes = body.len();
    let mut response = typed_response("application/json", Body::from(body), false);
    *response.status_mut() = status;
    response
}

fn local_error(status: StatusCode) -> &'static str {
    if status == StatusCode::UNAUTHORIZED {
        return "FORBIDDEN";
    }
    fallback_owner_error_code(status.as_u16())
}

#[cfg(test)]
#[path = "owner_tests.rs"]
mod tests;
