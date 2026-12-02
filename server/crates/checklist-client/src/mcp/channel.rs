//! JSON-line framing and session renewal on the private broker channel.

use crate::commands::{BrokerBinding, Enrollment, Error, FRAME_BYTES, Machine};
use serde_json::{Value, json};
use std::{
    io,
    pin::pin,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt},
    sync::oneshot,
    time::{Instant, sleep_until, timeout, timeout_at},
};
use uuid::Uuid;

use super::{Mcp, rpc_error, tool_error, unknown_outcome};

const REQUEST_BUDGET: Duration = Duration::from_secs(46);
const REFRESH_BUDGET: Duration = Duration::from_secs(4);
const FRAME_WRITE_BUDGET: Duration = Duration::from_secs(2);
const DEADLINE: &str = "broker_deadline_ms";

/// Convert the time left on the shim's monotonic cutoff to a same-host timestamp.
pub fn stamp_deadline(request: &mut Value, deadline: Instant) -> io::Result<()> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?;
    let remaining = deadline.saturating_duration_since(Instant::now());
    request[DEADLINE] =
        json!(u64::try_from((now + remaining).as_millis()).map_err(io::Error::other)?);
    Ok(())
}

fn broker_deadline(request: &Value) -> Option<Instant> {
    let expiry = UNIX_EPOCH.checked_add(Duration::from_millis(request[DEADLINE].as_u64()?))?;
    let now = Instant::now();
    let remaining = expiry.duration_since(SystemTime::now()).ok()?;
    Some(now + remaining.min(REQUEST_BUDGET))
}

/// Serve a channel after the host verifies its peer and origin. The supervisor
/// must reconfirm the same binding for each attestation and supply its current
/// machine credentials when enrollment is needed.
pub async fn serve(
    machine: &mut Machine,
    binding: &BrokerBinding,
    reader: &mut (impl AsyncBufRead + Unpin),
    writer: &mut (impl AsyncWrite + Unpin),
    mut verify_binding: impl AsyncFnMut(bool) -> io::Result<Option<Value>>,
) -> io::Result<()> {
    let mut enrolled = machine.enroll(binding).await.map_err(io::Error::other)?;
    let mut refresh_at = refresh_deadline(&enrolled);
    let mut mcp = Mcp::new(enrolled.session.clone());
    timeout(
        FRAME_WRITE_BUDGET,
        write_frame(writer, &json!({"ready":true})),
    )
    .await??;

    let mut buffer = Vec::new();
    loop {
        let frame = {
            let mut next = pin!(read_frame_into(reader, FRAME_BYTES, &mut buffer));
            loop {
                tokio::select! {
                    biased;
                    _ = sleep_until(refresh_at) => {
                        let renewed = renew(machine, &mut enrolled, binding, &mut verify_binding).await;
                        if let Err(error) = renewed {
                            eprintln!("Checklist conversation credential refresh failed: {error}");
                            if let Some(frame) = next.await? {
                                let request = decode_frame(&frame)?;
                                let response = refresh_failure(&request);
                                timeout(FRAME_WRITE_BUDGET, write_frame(writer, &response)).await??;
                            }
                            return Ok(());
                        }
                        mcp.session = enrolled.session.clone();
                        mcp.catalog.clear();
                        refresh_at = refresh_deadline(&enrolled);
                    }
                    frame = &mut next => break frame?,
                }
            }
        };
        let Some(frame) = frame else {
            return Ok(());
        };
        let request = decode_frame(&frame)?;
        if request == cancel_request(&request["cancel_request_id"]) {
            // A cancellation can cross a reply that was already sent.
            continue;
        }
        let id = request["id"].clone();
        let replay = requested_write_id(&request);
        let Some(deadline) = broker_deadline(&request) else {
            timeout(
                FRAME_WRITE_BUDGET,
                write_frame(writer, &request_timeout(id, replay)),
            )
            .await??;
            continue;
        };
        let (announce, mut notice) = oneshot::channel();
        let (acknowledge, acknowledged) = oneshot::channel();
        let mut acknowledge = Some(acknowledge);
        let exchange = mcp.exchange_with_dispatch(request, Some(deadline), async move |command| {
            announce.send(command).map_err(|_| Error::Network)?;
            acknowledged.await.map_err(|_| Error::Network)
        });
        let mut exchange = pin!(exchange);
        let mut announced = None;
        let (response, close) = loop {
            tokio::select! {
                biased;
                _ = sleep_until(deadline) => {
                    let confirmed = acknowledge.is_none();
                    let command = if confirmed { announced.flatten() } else { None };
                    break (request_timeout(id, command.or(replay)), announced.is_some() && !confirmed);
                }
                control = read_frame_into(reader, FRAME_BYTES, &mut buffer), if acknowledge.is_some() => {
                    let Some(frame) = control? else { return Ok(()); };
                    let control = decode_frame(&frame)?;
                    if control == cancel_request(&id) {
                        break (rpc_error(id, -32800, "Checklist request cancelled."), false);
                    }
                    let Some(command) = announced else {
                        return Err(io::Error::other("unexpected Checklist broker control frame"));
                    };
                    if control != dispatch_acknowledgment(&id, command) {
                        return Err(io::Error::other("invalid Checklist broker acknowledgment"));
                    }
                    if Instant::now() >= deadline {
                        break (request_timeout(id, replay), true);
                    }
                    // A socket write alone does not prove the shim saw the notice.
                    let _ = acknowledge.take().expect("acknowledgment still pending").send(());
                }
                response = &mut exchange => break (response, false),
                command = &mut notice, if announced.is_none() => {
                    let command = command.map_err(io::Error::other)?;
                    let frame = json!({"id":id,"dispatch_command_id":command});
                    timeout_at(deadline, write_frame(writer, &frame)).await??;
                    announced = Some(command);
                }
            }
        };
        timeout(FRAME_WRITE_BUDGET, write_frame(writer, &response)).await??;
        if close {
            // An acknowledgment may still be in flight.
            return Ok(());
        }
    }
}

fn request_timeout(id: Value, command: Option<Uuid>) -> Value {
    if let Some(command) = command {
        return unknown_outcome(id, command);
    }
    rpc_error(
        id,
        -32000,
        "Checklist broker request timed out before dispatch.",
    )
}

fn refresh_deadline(enrolled: &Enrollment) -> Instant {
    let expires = Instant::from_std(enrolled.expires_at);
    let lead = (expires.saturating_duration_since(Instant::now()) / 2).min(Duration::from_secs(60));
    expires - lead
}

async fn renew(
    machine: &mut Machine,
    enrolled: &mut Enrollment,
    binding: &BrokerBinding,
    verify_binding: &mut impl AsyncFnMut(bool) -> io::Result<Option<Value>>,
) -> io::Result<()> {
    timeout(FRAME_WRITE_BUDGET, verify_binding(false)).await??;
    match timeout(REFRESH_BUDGET, machine.refresh_session(enrolled, binding)).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) if !error.uncertain() => Err(io::Error::other(error)),
        // A refresh response may have been lost after rotation. Use a fresh
        // attestation and enrollment. Never present the spent refresh again.
        _ => {
            timeout(REFRESH_BUDGET, async {
                let credentials = verify_binding(true).await?.ok_or_else(|| {
                    io::Error::other("supervisor did not supply current machine credentials")
                })?;
                machine
                    .recover_session(enrolled, binding, credentials)
                    .await
                    .map_err(io::Error::other)
            })
            .await??;
            Ok(())
        }
    }
}

fn refresh_failure(request: &Value) -> Value {
    let id = request["id"].clone();
    let message = "Checklist could not refresh this verified conversation.";
    if request["method"] != "tools/call" {
        return rpc_error(id, -32000, message);
    }
    if let Some(command) = requested_write_id(request) {
        return unknown_outcome(id, command);
    }
    tool_error(id, "SESSION_REFRESH_FAILED", message, None)
}

/// An explicit replay ID can still be reported if the channel breaks before
/// the broker responds. IDs used by receipt reads do not identify new writes.
pub fn requested_write_id(request: &Value) -> Option<Uuid> {
    if request["method"] != "tools/call" {
        return None;
    }
    let params = &request["params"];
    let name = params["name"].as_str()?;
    if receipt_read(name) {
        return None;
    }
    let argument = super::existing_id(params["arguments"].get("command_id")).ok()?;
    let meta = super::existing_id(params["_meta"].get(super::COMMAND_ID)).ok()?;
    match (argument, meta) {
        (Some(arg), Some(meta)) if arg != meta => None,
        (arg, meta) => arg.or(meta),
    }
}

pub(super) fn receipt_read(name: &str) -> bool {
    matches!(name, "command_status" | "operation_get" | "operation_wait")
}

pub fn cancel_request(id: &Value) -> Value {
    json!({"cancel_request_id":id})
}

pub fn dispatch_acknowledgment(id: &Value, command: Option<Uuid>) -> Value {
    json!({"id":id,"acknowledged_command_id":command})
}

/// A notice for a read carries a null command ID. It still fences cancellation.
pub fn dispatched_command(frame: &Value, id: &Value) -> io::Result<Option<Option<Uuid>>> {
    let Some(command) = frame.get("dispatch_command_id") else {
        return Ok(None);
    };
    if frame["id"] != *id {
        return Err(io::Error::other("wrong Checklist broker dispatch ID"));
    }
    if command.is_null() {
        return Ok(Some(None));
    }
    command
        .as_str()
        .and_then(|value| Uuid::parse_str(value).ok())
        .map(|command| Some(Some(command)))
        .ok_or_else(|| io::Error::other("invalid Checklist broker command ID"))
}

pub async fn read_frame(
    input: &mut (impl AsyncBufRead + Unpin),
    limit: usize,
) -> io::Result<Option<Vec<u8>>> {
    read_frame_into(input, limit, &mut Vec::new()).await
}

/// The caller owns the partial frame so a select branch can stop and resume.
pub async fn read_frame_into(
    input: &mut (impl AsyncBufRead + Unpin),
    limit: usize,
    frame: &mut Vec<u8>,
) -> io::Result<Option<Vec<u8>>> {
    loop {
        let chunk = input.fill_buf().await?;
        if chunk.is_empty() {
            return if frame.is_empty() {
                Ok(None)
            } else {
                Err(io::Error::other("incomplete Checklist JSON frame"))
            };
        }
        let newline = chunk.iter().position(|byte| *byte == b'\n');
        let count = newline.unwrap_or(chunk.len());
        if count > limit - frame.len() {
            return Err(io::Error::other("Checklist JSON frame exceeds the limit"));
        }
        frame.extend_from_slice(&chunk[..count]);
        input.consume(count + usize::from(newline.is_some()));
        if newline.is_some() {
            return Ok(Some(std::mem::take(frame)));
        }
    }
}

pub async fn read_value(input: &mut (impl AsyncBufRead + Unpin)) -> io::Result<Value> {
    let bytes = read_frame(input, FRAME_BYTES)
        .await?
        .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "Checklist channel closed"))?;
    decode_frame(&bytes)
}

pub fn decode_frame(bytes: &[u8]) -> io::Result<Value> {
    serde_json::from_slice(bytes).map_err(|_| io::Error::other("invalid Checklist JSON frame"))
}

pub async fn write_frame(output: &mut (impl AsyncWrite + Unpin), value: &Value) -> io::Result<()> {
    let mut frame =
        serde_json::to_vec(value).map_err(|_| io::Error::other("invalid Checklist JSON"))?;
    if frame.len() > FRAME_BYTES {
        return Err(io::Error::other("Checklist JSON frame exceeds the limit"));
    }
    frame.push(b'\n');
    output.write_all(&frame).await?;
    output.flush().await
}
