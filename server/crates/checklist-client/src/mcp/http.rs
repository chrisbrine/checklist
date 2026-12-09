use super::{
    Mcp, PROTOCOL, channel, existing_id, known_outcome,
    transfer_commit::{CommitRetry, in_flight},
};
use crate::commands::{
    Error, FRAME_BYTES, Session, events::Sse, media_type, read_json, send, with_json,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::{Method, Response, StatusCode};
use serde_json::{Value, json};
use std::{pin::pin, time::Duration};
use tokio::time::{Instant, timeout, timeout_at};
use uuid::Uuid;

const WRITE_ATTEMPT: Duration = Duration::from_secs(22);
const LIVE_CHECK_INTERVAL: Duration = Duration::from_secs(1);

impl Mcp {
    pub(super) async fn retry_attachment(
        &self,
        reply: Result<Value, Error>,
        id: &Value,
        params: &Value,
        (command, deadline): (Uuid, Instant),
        check: &mut channel::LiveBinding<
            '_,
            impl AsyncFnMut(bool) -> std::io::Result<Option<Value>>,
        >,
    ) -> Result<Value, Error> {
        let mut reply = reply?;
        let mut retry = CommitRetry::new(deadline);
        while in_flight(&reply["result"]["structuredContent"], command) && retry.ready().await {
            let attempt = self.replay_attachment(id, params, (command, deadline), check);
            match timeout_at(retry.cutoff, attempt).await {
                Ok(result) => reply = result?,
                Err(_) => break,
            }
        }
        Ok(reply)
    }

    async fn replay_attachment(
        &self,
        id: &Value,
        params: &Value,
        (command, deadline): (Uuid, Instant),
        check: &mut channel::LiveBinding<
            '_,
            impl AsyncFnMut(bool) -> std::io::Result<Option<Value>>,
        >,
    ) -> Result<Value, Error> {
        check.verify().await.map_err(|_| Error::Unknown(command))?;
        self.pending_reply(id, params, command, Some(deadline), check)
            .await
            .map_err(|_| Error::Unknown(command))
    }

    pub(super) async fn pending_reply(
        &self,
        id: &Value,
        params: &Value,
        command: Uuid,
        deadline: Option<Instant>,
        check: &mut channel::LiveBinding<
            '_,
            impl AsyncFnMut(bool) -> std::io::Result<Option<Value>>,
        >,
    ) -> Result<Value, Error> {
        let attempt = post(
            &self.session,
            id,
            "tools/call",
            params,
            WRITE_ATTEMPT,
            deadline,
        );
        let mut attempt = pin!(attempt);
        let reply = loop {
            match timeout(LIVE_CHECK_INTERVAL, attempt.as_mut()).await {
                Ok(reply) => break reply,
                Err(_) => check.verify().await.map_err(|_| Error::Unknown(command))?,
            }
        };
        let reply = reply.inspect_err(|error| check.fence_http(error))?;
        let result = &reply["result"];
        let data = &result["structuredContent"];
        if let Some(server_id) = data.get("command_id")
            && existing_id(Some(server_id)).ok() != Some(Some(command))
        {
            return Err(Error::Protocol("command reply has a different ID"));
        }
        if known_outcome(data, command).is_none()
            && data["command_outcome"] != "unknown"
            && result["isError"] != true
            && reply["error"]["code"] != -32602
        {
            return Err(Error::Protocol("missing command outcome"));
        }
        Ok(reply)
    }
}

pub(super) async fn post(
    session: &Session,
    id: &Value,
    method: &str,
    params: &Value,
    budget: Duration,
    deadline: Option<Instant>,
) -> Result<Value, Error> {
    let body = request_body(id, method, params)?;
    let mut request = session
        .request(Method::POST, &["mcp"])
        .timeout(budget)
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", PROTOCOL)
        .header("mcp-method", method);

    let name = match method {
        "tools/call" | "prompts/get" => Some("name"),
        "resources/read" => Some("uri"),
        _ => None,
    };
    if let Some(field) = name {
        let value = params[field]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 4096)
            .ok_or(Error::Invalid("missing MCP name or resource URI"))?;
        request = request.header("mcp-name", header_value(value));
    }
    let request = with_json(request, &body)?;
    if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
        return Err(Error::Network);
    }
    read_response(id, send(request).await?).await
}

pub(super) fn request_body(id: &Value, method: &str, params: &Value) -> Result<Value, Error> {
    let mut params = params.clone();
    let meta = &mut params["_meta"];
    if !meta.is_null() && !meta.is_object() {
        return Err(Error::Invalid("invalid request metadata"));
    }
    // Provider thread IDs are corroboration for the local supervisor only.
    // They do not select an issuer on the server.
    if let Some(meta) = meta.as_object_mut() {
        meta.remove("threadId");
    }
    meta["io.modelcontextprotocol/protocolVersion"] = json!(PROTOCOL);
    meta["io.modelcontextprotocol/clientInfo"] =
        json!({"name":"Checklist","version":env!("CARGO_PKG_VERSION")});
    meta["io.modelcontextprotocol/clientCapabilities"] = json!({});
    Ok(json!({"jsonrpc":"2.0", "id":id, "method":method, "params":params}))
}

async fn read_response(id: &Value, response: Response) -> Result<Value, Error> {
    let status = response.status();
    if status.is_redirection()
        || status.is_server_error()
        || matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN)
    {
        return Err(Error::Http(status));
    }
    if status.is_success() && media_type(&response, "text/event-stream") {
        let mut stream = Sse::new(response, FRAME_BYTES)?;
        while let Some(frame) = stream.next().await? {
            let response: Value = serde_json::from_str(&frame.data)
                .map_err(|_| Error::Protocol("invalid MCP event"))?;
            if response.get("id").is_none() && response["method"].as_str().is_some() {
                continue;
            }
            return validate_response(id, response);
        }
        return Err(Error::Network);
    }
    if !media_type(&response, "application/json") {
        return Err(Error::Http(status));
    }
    validate_response(id, read_json(response).await?)
}

fn validate_response(id: &Value, response: Value) -> Result<Value, Error> {
    let result = response.get("result").is_some();
    let error = response["error"].is_object();
    if response["jsonrpc"] != "2.0" || &response["id"] != id || result == error {
        return Err(Error::Protocol(
            "invalid MCP response or request ID mismatch",
        ));
    }
    Ok(response)
}

fn header_value(value: &str) -> String {
    if value.trim_matches([' ', '\t']) == value
        && value.bytes().all(|b| matches!(b, b'\t' | b' '..=b'~'))
        && !(value.starts_with("=?base64?") && value.ends_with("?="))
    {
        value.to_owned()
    } else {
        format!("=?base64?{}?=", STANDARD.encode(value))
    }
}
