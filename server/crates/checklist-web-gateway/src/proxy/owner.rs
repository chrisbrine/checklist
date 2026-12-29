use super::*;
use crate::{identity::OwnerChallenge, wire};
use axum::{Json, body::to_bytes};
use checklist_domain::{
    browser_selector::identifier_valid,
    browser_write::{
        BrowserAction, CHALLENGE_PATH, CommandReceipt, WriteInput, canonical_command_id,
    },
};
use serde::Deserialize;
use serde_json::{Value, json};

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
            .unwrap_or_else(|status| error(status, local_error(status)))
    }

    async fn handle_owner_write(
        &self,
        request: &Parts,
        body: Body,
        action: BrowserAction,
        receipt: &mut Receipt,
    ) -> Result<Response, StatusCode> {
        admission::owner_write(&request.headers, &self.config)?;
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
        let bytes = match write_reply(reply, session, 8192).await? {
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

async fn parse_body(body: Body, action: BrowserAction) -> Result<WriteInput, StatusCode> {
    let bytes = to_bytes(body, action.body_limit())
        .await
        .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?;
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
            Ok(WriteReply::Error(error(status, local_error(status))))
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
    Ok(WriteReply::Error(error(
        status,
        code.unwrap_or_else(|| local_error(status)),
    )))
}

async fn finish(
    reply: reqwest::Response,
    input: &WriteInput,
    action: BrowserAction,
    session: &Session,
    receipt: &mut Receipt,
) -> Result<Response, StatusCode> {
    let bytes = match write_reply(reply, session, 256 * 1024).await? {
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

fn error(status: StatusCode, code: &str) -> Response {
    if status == StatusCode::FORBIDDEN && code == "CAPABILITY_FORBIDDEN" {
        return super::page::capability_forbidden();
    }
    let body: Value = json!({"error":{"code":code,"details":{}}});
    (status, Json(body)).into_response()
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
}
