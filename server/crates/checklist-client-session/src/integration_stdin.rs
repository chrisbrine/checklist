//! Broker-side `checklist/integration_stdin` staging and connect/edit execution (`CL-751`, §7.1).

use crate::{INTEGRATION_STDIN_METHOD, Session, zeroize_bytes, zeroize_string};
use checklist_client_transport::{Error, REQUEST_TIME, http::read_reply, mcp::rpc_error};
use reqwest::{Method, header};
use serde_json::{Map, Value, json};
use std::{fmt, io};

const MAX_SECRET_BYTES: usize = 32 * 1024;

struct ZeroizingSecret(Vec<u8>);

impl ZeroizingSecret {
    fn from_string(s: String) -> Self {
        Self(s.into_bytes())
    }

    fn as_str(&self) -> Result<&str, &'static str> {
        std::str::from_utf8(&self.0).map_err(|_| "secret_payload must be UTF-8")
    }
}

impl Drop for ZeroizingSecret {
    fn drop(&mut self) {
        zeroize_bytes(&mut self.0);
    }
}

impl fmt::Debug for ZeroizingSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ZeroizingSecret([REDACTED])")
    }
}

enum StdinAction {
    Connect,
    Edit {
        connection_id: String,
        expected_revision: i64,
    },
}

struct ParsedRequest {
    action: StdinAction,
    provider_id: String,
    host: Option<String>,
    credential_kind: Option<String>,
    account_display: Option<String>,
}

/// Validated `checklist/integration_stdin` request holding its zeroizing secret until staged.
pub struct ParsedIntegrationStdin {
    id: Value,
    parsed: ParsedRequest,
    secret: ZeroizingSecret,
}

/// Staged `checklist/integration_stdin` request whose raw secret has already been zeroized.
pub struct StagedIntegrationStdin {
    id: Value,
    parsed: ParsedRequest,
    handle: String,
}

impl ParsedIntegrationStdin {
    /// Validate `request` and move its secret into zeroizing storage before any verification.
    pub fn parse(mut request: Value) -> Result<Self, Value> {
        let id = request.get("id").cloned().unwrap_or(Value::Null);
        let (parsed, secret) =
            parse_request(&mut request).map_err(|msg| rpc_error(id.clone(), -32602, msg))?;
        Ok(Self { id, parsed, secret })
    }

    /// Consume the parsed request (zeroizing its secret) and return its JSON-RPC id.
    pub fn into_id(self) -> Value {
        self.id
    }

    /// Stage the secret over `session` and immediately drop/zeroize it before returning the handle.
    pub async fn stage(self, session: &Session) -> Result<StagedIntegrationStdin, Value> {
        let Self { id, parsed, secret } = self;
        let staged = stage_token(session, &parsed, &secret).await;
        drop(secret);
        match staged {
            Ok(StageOutcome::Handle(handle)) => Ok(StagedIntegrationStdin { id, parsed, handle }),
            Ok(StageOutcome::Refused(body)) => Err(ok_result(id, body)),
            Err(err) => Err(transport_error(id, err)),
        }
    }
}

impl StagedIntegrationStdin {
    /// Consume the staged request and return its JSON-RPC id.
    pub fn into_id(self) -> Value {
        self.id
    }

    /// Execute `integration_connect` or `integration_connection_edit` using the staged handle.
    pub async fn submit(self, session: &Session) -> Value {
        match submit_command(session, &self.parsed, &self.handle).await {
            Ok(reply) => ok_result(self.id, reply),
            Err(err) => transport_error(self.id, err),
        }
    }
}

/// Build the broker JSON-RPC reply for a failed live channel verification.
pub fn channel_verification_error(id: Value, message: &str) -> Value {
    broker_error(id, "CHANNEL_VERIFICATION_FAILED", message)
}

/// Stage a stdin credential over `session` and execute `integration_connect` or
/// `integration_connection_edit` without leaking the raw token to logs or command bodies.
pub async fn execute_integration_stdin(
    session: &Session,
    request: Value,
    verify: &mut impl AsyncFnMut() -> io::Result<()>,
) -> Value {
    let parsed = match ParsedIntegrationStdin::parse(request) {
        Ok(parsed) => parsed,
        Err(reply) => return reply,
    };
    if let Err(err) = verify().await {
        return channel_verification_error(parsed.into_id(), &err.to_string());
    }
    let staged = match parsed.stage(session).await {
        Ok(staged) => staged,
        Err(reply) => return reply,
    };
    if let Err(err) = verify().await {
        return channel_verification_error(staged.into_id(), &err.to_string());
    }
    staged.submit(session).await
}

fn parse_request(request: &mut Value) -> Result<(ParsedRequest, ZeroizingSecret), &'static str> {
    if request["jsonrpc"] != "2.0" || request["method"] != INTEGRATION_STDIN_METHOD {
        return Err("invalid integration_stdin JSON-RPC envelope");
    }
    let Some(params) = request.get_mut("params").and_then(Value::as_object_mut) else {
        return Err("params must be an object");
    };
    let secret = take_secret(params)?;
    let provider_id = take_required_str(params, "provider_id")?;
    let action = parse_action(params)?;
    Ok((
        ParsedRequest {
            action,
            provider_id,
            host: take_opt_str(params, "host")?,
            credential_kind: take_opt_str(params, "credential_kind")?,
            account_display: take_opt_str(params, "account_display")?,
        },
        secret,
    ))
}

fn take_secret(params: &mut Map<String, Value>) -> Result<ZeroizingSecret, &'static str> {
    let raw = match params.remove("secret_payload") {
        Some(Value::String(mut s)) => {
            let owned = std::mem::take(&mut s);
            zeroize_string(&mut s);
            owned
        }
        _ => return Err("secret_payload must be a non-empty string"),
    };
    let secret = ZeroizingSecret::from_string(raw);
    let trimmed_len = secret.as_str()?.trim().len();
    if trimmed_len == 0 || secret.0.len() > MAX_SECRET_BYTES {
        return Err("secret_payload must be 1..=32768 UTF-8 bytes");
    }
    Ok(secret)
}

fn parse_action(params: &Map<String, Value>) -> Result<StdinAction, &'static str> {
    match params.get("action").and_then(Value::as_str) {
        Some("connect") => Ok(StdinAction::Connect),
        Some("edit") => {
            let connection_id = take_required_str(params, "connection_id")?;
            let expected_revision = params
                .get("expected_revision")
                .and_then(Value::as_i64)
                .filter(|r| *r >= 0)
                .ok_or("expected_revision must be a non-negative integer")?;
            Ok(StdinAction::Edit {
                connection_id,
                expected_revision,
            })
        }
        _ => Err("action must be 'connect' or 'edit'"),
    }
}

fn take_required_str(params: &Map<String, Value>, key: &str) -> Result<String, &'static str> {
    params
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or("missing required string field")
}

fn take_opt_str(params: &Map<String, Value>, key: &str) -> Result<Option<String>, &'static str> {
    match params.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err("optional parameter must be string"),
    }
}

enum StageOutcome {
    Handle(String),
    Refused(Value),
}

async fn stage_token(
    session: &Session,
    parsed: &ParsedRequest,
    secret: &ZeroizingSecret,
) -> Result<StageOutcome, Error> {
    let secret_str = secret
        .as_str()
        .map_err(|_| Error::Invalid("stdin token is not UTF-8"))?;
    let mut payload = json!({
        "provider_id": parsed.provider_id,
        "method_kind": "token",
        "secret_payload": secret_str,
    });
    if let Some(host) = &parsed.host {
        payload["host"] = json!(host);
    }
    if let Some(kind) = &parsed.credential_kind {
        payload["credential_kind"] = json!(kind);
    }
    if let Some(display) = &parsed.account_display {
        payload["account_hint"] = json!(display);
    }
    let body = serde_json::to_vec(&payload).map_err(|_| Error::Invalid("invalid stage JSON"))?;
    if let Some(Value::String(s)) = payload.get_mut("secret_payload") {
        zeroize_string(s);
    }
    let req = session
        .single_use_request(
            Method::POST,
            &["v1", "integrations", "credentials", "stage"],
        )
        .header(header::CONTENT_TYPE, "application/json")
        .body(body);
    let reply = read_reply(req).await?;
    if reply.get("error").is_some() {
        return Ok(StageOutcome::Refused(reply));
    }
    let handle = reply["data"]["credential_handle"]
        .as_str()
        .filter(|h| !h.is_empty())
        .ok_or(Error::Protocol("missing credential_handle in stage reply"))?;
    Ok(StageOutcome::Handle(handle.to_owned()))
}

async fn submit_command(
    session: &Session,
    parsed: &ParsedRequest,
    handle: &str,
) -> Result<Value, Error> {
    let admission = session.admit().await?;
    let (method, mut payload) = match &parsed.action {
        StdinAction::Connect => {
            let mut body = json!({
                "provider_id": parsed.provider_id,
                "setup_method": "token",
                "credential_handle": handle,
            });
            if let Some(host) = &parsed.host {
                body["host"] = json!(host);
            }
            ("integration_connect", body)
        }
        StdinAction::Edit {
            connection_id,
            expected_revision,
        } => (
            "integration_connection_edit",
            json!({
                "connection_id": connection_id,
                "expected_revision": expected_revision,
                "credential_handle": handle,
            }),
        ),
    };
    if let Some(display) = &parsed.account_display {
        payload["account_display"] = json!(display);
    }
    let body = serde_json::to_vec(&payload).map_err(|_| Error::Invalid("invalid command JSON"))?;
    let mut proof = header::HeaderValue::from_str(admission.proof())
        .map_err(|_| Error::Protocol("invalid command admission"))?;
    proof.set_sensitive(true);
    let req = session
        .single_use_request(Method::POST, &["v1", "commands", method])
        .header(header::CONTENT_TYPE, "application/json")
        .header("checklist-command-id", admission.command_id.to_string())
        .header("checklist-command-admission", proof)
        .body(body)
        .timeout(REQUEST_TIME);
    read_reply(req).await
}

fn ok_result(id: Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn broker_error(id: Value, code: &str, message: &str) -> Value {
    ok_result(
        id,
        json!({"error": {"code": code, "message": message, "details": {}}}),
    )
}

fn transport_error(id: Value, err: Error) -> Value {
    let code = match err {
        Error::Invalid(_) => "INVALID_INPUT",
        Error::Http(s) if matches!(s.as_u16(), 401 | 403) => "NOT_AUTHORIZED",
        _ => "CHECKLIST_UNAVAILABLE",
    };
    broker_error(id, code, &err.to_string())
}
