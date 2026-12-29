//! Verified broker transport (machine-host `CHECKLIST_BROKER_FD` and Linux container-host socket)
//! for `checklist integration connect|edit --token-stdin` (`CL-751`).

#[cfg(all(target_os = "linux", not(test)))]
use checklist_cli_container_host::shim::INTEGRATION_SOCKET;
use checklist_cli_host::shim::Channel;
#[cfg(target_os = "linux")]
use checklist_client::commands::zeroize_bytes;
use checklist_client::commands::{INTEGRATION_STDIN_METHOD, zeroize_string};
use checklist_integration_bridge::cli_stdin::{StdinTarget, read_token_from_reader};
use serde_json::{Value, json};
#[cfg(target_os = "linux")]
use std::path::Path;
use std::{
    io::{self, Read},
    process::ExitCode,
};
#[cfg(target_os = "linux")]
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[cfg(not(test))]
pub(super) async fn run_via_broker<R: Read>(
    server: &str,
    cmd: &super::IntegrationCommand,
    reader: &mut R,
) -> Result<Value, Box<dyn std::error::Error>> {
    let mut request = build_broker_request(&cmd.target, cmd.session_id.as_deref(), reader)?;
    if let Some(mut channel) = Channel::discover(server)? {
        let reply = exchange_via_machine_channel(&mut channel, &mut request).await;
        zeroize_request_secret(&mut request);
        return Ok(reply?);
    }
    #[cfg(target_os = "linux")]
    if Path::new(INTEGRATION_SOCKET).exists() {
        let reply =
            exchange_via_container_socket(Path::new(INTEGRATION_SOCKET), &mut request).await;
        zeroize_request_secret(&mut request);
        return Ok(reply?);
    }
    zeroize_request_secret(&mut request);
    Err(missing_auth_message(&cmd.bearer_env).into())
}

#[cfg(not(test))]
fn missing_auth_message(bearer_env: &str) -> String {
    #[cfg(target_os = "linux")]
    let extra = format!(" or container broker socket {INTEGRATION_SOCKET}");
    #[cfg(not(target_os = "linux"))]
    let extra = "";
    format!(
        "missing bearer token in {bearer_env} and no verified Checklist broker channel (CHECKLIST_BROKER_FD{extra}) is available"
    )
}

pub(super) fn build_broker_request<R: Read>(
    target: &StdinTarget,
    session_id: Option<&str>,
    reader: &mut R,
) -> Result<Value, Box<dyn std::error::Error>> {
    let secret = read_token_from_reader(reader)?;
    let mut params = build_target_params(target, secret.as_str()?);
    drop(secret);
    if let Some(sid) = session_id {
        params["session_id"] = json!(sid);
    }
    Ok(json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": INTEGRATION_STDIN_METHOD,
        "params": params,
    }))
}

fn build_target_params(target: &StdinTarget, secret: &str) -> Value {
    let (mut p, host, kind, display) = match target {
        StdinTarget::Connect {
            provider_id,
            host,
            credential_kind,
            account_display,
        } => (
            json!({ "action": "connect", "provider_id": provider_id, "secret_payload": secret }),
            host.as_deref(),
            *credential_kind,
            account_display.as_deref(),
        ),
        StdinTarget::Edit {
            connection_id,
            provider_id,
            expected_revision,
            host,
            credential_kind,
            account_display,
        } => (
            json!({
                "action": "edit",
                "connection_id": connection_id,
                "provider_id": provider_id,
                "expected_revision": expected_revision,
                "secret_payload": secret,
            }),
            host.as_deref(),
            *credential_kind,
            account_display.as_deref(),
        ),
    };
    if let Some(h) = host {
        p["host"] = json!(h);
    }
    if let Some(k) = kind {
        p["credential_kind"] = json!(k);
    }
    if let Some(d) = display {
        p["account_display"] = json!(d);
    }
    p
}

pub(super) fn zeroize_request_secret(request: &mut Value) {
    if let Some(Value::String(secret)) = request["params"].get_mut("secret_payload") {
        zeroize_string(secret);
    }
}

pub(super) async fn exchange_via_machine_channel(
    channel: &mut Channel,
    request: &mut Value,
) -> io::Result<Value> {
    let reply = channel.exchange(request).await;
    zeroize_request_secret(request);
    extract_broker_result(reply?)
}

#[cfg(target_os = "linux")]
pub(super) async fn exchange_via_container_socket(
    socket: &Path,
    request: &mut Value,
) -> io::Result<Value> {
    let mut stream = tokio::net::UnixStream::connect(socket).await.map_err(|e| {
        io::Error::new(
            e.kind(),
            format!(
                "Checklist container integration broker is not available at {}: {e}",
                socket.display()
            ),
        )
    })?;
    let mut wire = serde_json::to_vec(request).map_err(io::Error::other)?;
    wire.push(b'\n');
    let write_res = stream.write_all(&wire).await;
    zeroize_bytes(&mut wire);
    zeroize_request_secret(request);
    write_res?;
    let _ = stream.shutdown().await;
    let mut raw = Vec::new();
    stream.take(256 * 1024 + 1).read_to_end(&mut raw).await?;
    if raw.len() > 256 * 1024 {
        return Err(io::Error::other("integration broker reply exceeds 256 KiB"));
    }
    let reply: Value = serde_json::from_slice(&raw)
        .map_err(|_| io::Error::other("invalid JSON reply from integration broker"))?;
    extract_broker_result(reply)
}

fn extract_broker_result(mut reply: Value) -> io::Result<Value> {
    if let Some(result) = reply.get_mut("result") {
        return Ok(result.take());
    }
    let msg = reply["error"]["message"]
        .as_str()
        .unwrap_or("Checklist integration broker returned an error");
    Err(io::Error::other(msg.to_owned()))
}

pub(super) fn broker_exit_code(result: &Value) -> ExitCode {
    if result.get("error").is_some() || result["command_outcome"] == "rejected" {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}
