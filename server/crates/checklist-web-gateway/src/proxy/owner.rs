use super::*;
use crate::{identity::OwnerChallenge, wire};
use axum::{Json, body::HttpBody};
use checklist_domain::{
    browser_selector::identifier_valid,
    browser_write::{
        BrowserAction, CHALLENGE_PATH, CommandReceipt, WriteInput, canonical_command_id,
    },
};
use futures_util::StreamExt;
use serde::Deserialize;
use serde_json::json;

impl Gateway {
    pub(super) async fn owner_write(
        &self,
        request: &Parts,
        body: Body,
        action: BrowserAction,
        receipt: &mut Receipt,
    ) -> Response {
        self.handle_owner_write(request, body, action, receipt)
            .await
            .unwrap_or_else(|status| error_response(status, local_error(status), receipt))
    }

    async fn handle_owner_write(
        &self,
        request: &Parts,
        body: Body,
        action: BrowserAction,
        receipt: &mut Receipt,
    ) -> Result<Response, StatusCode> {
        admission::owner_write(&request.headers, &self.config)?;
        receipt.caller = admission::Caller::Owner.label();
        if request.uri.query().is_some() {
            return Err(StatusCode::BAD_REQUEST);
        }
        let cookie = admission::session_cookie(&request.headers)?;
        let session = self
            .sessions
            .get(cookie, &self.config.expected_login, false)?;
        admission::require_csrf(&request.headers, &session.csrf)?;
        let session = self
            .sessions
            .get(cookie, &self.config.expected_login, true)?;
        let call = async {
            let input = parse_body(body, action).await?;
            self.submit_owner(request.uri.path(), input, action, &session, receipt)
                .await
        };
        self.session_call(&session, call).await
    }

    async fn submit_owner(
        &self,
        path: &str,
        mut input: WriteInput,
        action: BrowserAction,
        session: &Session,
        receipt: &mut Receipt,
    ) -> Result<Response, StatusCode> {
        let access = self.access(session).await?;
        let upstream = |path: &str| {
            self.api
                .browser_request(Method::POST, path, &[], &session.upstream_id)
                .bearer_auth(&access.token)
                .header(header::CONTENT_TYPE, "application/json")
        };
        let mut challenge_body = json!({
            "method":action,"project_id":input.project_id,"args":input.args,
        });
        if let Some(id) = input.command_id.as_ref() {
            challenge_body["command_id"] = json!(id);
        }
        let reply = upstream(CHALLENGE_PATH)
            .body(challenge_body.to_string())
            .send()
            .await
            .map_err(|_| BAD_GATEWAY)?;
        let bytes = match write_reply(reply, session, 8192, receipt).await? {
            WriteReply::Error(response) => return Ok(response),
            WriteReply::Ok(bytes) => bytes,
        };
        let challenge: OwnerChallenge = wire::decode(&bytes).map_err(|_| BAD_GATEWAY)?;
        let signature = self
            .identity
            .sign_owner(&challenge, action, &input, &session.upstream_id)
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
        finish(reply, &input, action, session, receipt).await
    }
}

async fn read_bounded_body(body: Body, limit: usize) -> Result<Vec<u8>, StatusCode> {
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

async fn parse_body(body: Body, action: BrowserAction) -> Result<WriteInput, StatusCode> {
    let bytes = read_bounded_body(body, action.body_limit()).await?;
    let input: WriteInput =
        checklist_domain::json_input::decode_unique(&bytes).map_err(|_| StatusCode::BAD_REQUEST)?;
    if !identifier_valid(&input.project_id)
        || !input.args.is_object()
        || input
            .command_id
            .as_deref()
            .is_some_and(|id| !canonical_command_id(id))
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
    reply: reqwest::Response,
    session: &Session,
    limit: usize,
    receipt: &mut Receipt,
) -> Result<WriteReply, StatusCode> {
    let status = reply.status();
    if status == StatusCode::UNAUTHORIZED {
        session.revoked.cancel();
        return Err(status);
    }
    if !matches!(status.as_u16(), 200 | 400 | 403 | 404 | 409 | 413 | 422) {
        return Err(BAD_GATEWAY);
    }
    if !upstream::content_type(reply.headers(), "application/json") {
        return if status == StatusCode::OK {
            Err(BAD_GATEWAY)
        } else {
            Ok(WriteReply::Error(error_response(
                status,
                local_error(status),
                receipt,
            )))
        };
    }
    let bytes = upstream::read_body(reply, limit)
        .await
        .map_err(|_| BAD_GATEWAY)?;
    if status == StatusCode::OK {
        return Ok(WriteReply::Ok(bytes));
    }
    let code = wire::decode::<ErrorEnvelope>(&bytes)
        .ok()
        .map(|value| value.error.code);
    let code = code.as_deref().filter(|code| {
        (1..=64).contains(&code.len())
            && code
                .bytes()
                .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
    });
    Ok(WriteReply::Error(error_response(
        status,
        code.unwrap_or_else(|| local_error(status)),
        receipt,
    )))
}

async fn finish(
    reply: reqwest::Response,
    input: &WriteInput,
    action: BrowserAction,
    session: &Session,
    receipt: &mut Receipt,
) -> Result<Response, StatusCode> {
    let bytes = match write_reply(reply, session, 256 * 1024, receipt).await? {
        WriteReply::Error(response) => return Ok(response),
        WriteReply::Ok(bytes) => bytes,
    };
    let result: CommandReceipt = wire::decode(&bytes).map_err(|_| BAD_GATEWAY)?;
    if !result.matches(&input.project_id, action)
        || input.command_id.as_deref() != Some(result.command_id.as_str())
    {
        return Err(BAD_GATEWAY);
    }
    receipt.bytes = bytes.len();
    Ok(Json(result).into_response())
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
    match status {
        StatusCode::BAD_REQUEST => "INVALID_INPUT",
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => "FORBIDDEN",
        StatusCode::NOT_FOUND => "NOT_FOUND",
        StatusCode::CONFLICT => "CONFLICT",
        StatusCode::PAYLOAD_TOO_LARGE => "RESULT_TOO_LARGE",
        StatusCode::UNPROCESSABLE_ENTITY => "INVALID_INPUT",
        _ => "STORE_UNAVAILABLE",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn rejects_duplicate_arguments() {
        invalid(r#"{"project_id":"p","args":{"body":"first","body":"second"}}"#).await;
    }

    #[tokio::test]
    async fn rejects_explicit_null_command_id() {
        invalid(r#"{"project_id":"p","args":{"body":"test"},"command_id":null}"#).await;
    }

    async fn invalid(input: &'static str) {
        assert_eq!(
            parse_body(Body::from(input), BrowserAction::MessageSend)
                .await
                .err(),
            Some(StatusCode::BAD_REQUEST)
        );
    }

    async fn broken_chunk() -> std::result::Result<axum::body::Bytes, std::io::Error> {
        Err(std::io::Error::other("broken pipe"))
    }

    #[tokio::test]
    async fn parse_body_classifies_length_limit_as_413_and_io_error_as_400() {
        let oversized = vec![b'a'; BrowserAction::MessageSend.body_limit() + 1];
        assert_eq!(
            parse_body(Body::from(oversized), BrowserAction::MessageSend)
                .await
                .err(),
            Some(StatusCode::PAYLOAD_TOO_LARGE)
        );
        let failing = Body::from_stream(futures_util::stream::once(broken_chunk()));
        assert_eq!(
            parse_body(failing, BrowserAction::MessageSend).await.err(),
            Some(StatusCode::BAD_REQUEST)
        );
    }

    #[test]
    fn owner_error_response_records_receipt_bytes() {
        let mut receipt = Receipt::new();
        let forbidden = error_response(StatusCode::FORBIDDEN, "CAPABILITY_FORBIDDEN", &mut receipt);
        assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);
        assert_eq!(
            receipt.bytes,
            super::super::page::CAPABILITY_FORBIDDEN_BYTES
        );

        let mut conflict_receipt = Receipt::new();
        let conflict = error_response(StatusCode::CONFLICT, "CONFLICT", &mut conflict_receipt);
        assert_eq!(conflict.status(), StatusCode::CONFLICT);
        assert!(conflict_receipt.bytes > 0);
    }

    #[tokio::test]
    async fn handle_owner_write_records_owner_caller_and_bytes_on_refusal() {
        let addr: std::net::SocketAddr = "127.0.0.1:9".parse().unwrap();
        let mut config = crate::config::Config::fixture(addr);
        config.allow_owner_writes = true;
        let api = crate::upstream::fixture(addr);
        let (identity, _) = crate::identity::Identity::fixture(
            &config,
            &api,
            uuid::Uuid::new_v4(),
            uuid::Uuid::new_v4(),
        );
        let gateway = Gateway::new(config, vec![1; 32], api, identity).unwrap();
        let request = axum::http::Request::builder()
            .method(Method::POST)
            .uri("/v1/commands/message_send?extra=1")
            .header("x-checklist-verified-user", "fixture")
            .header("x-checklist-verified-origin", "https://fixture.test")
            .header("sec-fetch-site", "same-origin")
            .header("sec-fetch-mode", "cors")
            .header("sec-fetch-dest", "empty")
            .header(header::ORIGIN, "https://fixture.test")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::empty())
            .unwrap();
        let (parts, body) = request.into_parts();
        let mut receipt = Receipt::new();
        let out = gateway
            .owner_write(&parts, body, BrowserAction::MessageSend, &mut receipt)
            .await;
        assert_eq!(out.status(), StatusCode::BAD_REQUEST);
        assert_eq!(receipt.caller, "owner");
        assert!(receipt.bytes > 0);
    }
}
