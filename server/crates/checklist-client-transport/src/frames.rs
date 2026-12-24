use crate::FRAME_BYTES;
use serde_json::{Value, json};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use std::{
    future::poll_fn,
    io,
    pin::{Pin, pin},
    task::{Poll, ready},
};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};
use tokio::time::Instant;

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
        match append_chunk(input, limit, frame).await? {
            FrameProgress::More => (),
            FrameProgress::Done => return Ok(Some(std::mem::take(frame))),
            FrameProgress::Eof => return Ok(None),
        }
    }
}

enum FrameProgress {
    More,
    Done,
    Eof,
}

async fn append_chunk(
    input: &mut (impl AsyncBufRead + Unpin),
    limit: usize,
    frame: &mut Vec<u8>,
) -> io::Result<FrameProgress> {
    let chunk = input.fill_buf().await?;
    if chunk.is_empty() && frame.is_empty() {
        return Ok(FrameProgress::Eof);
    }
    if chunk.is_empty() {
        let error = "incomplete Checklist JSON frame";
        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, error));
    }
    let newline = chunk.iter().position(|byte| *byte == b'\n');
    let count = newline.unwrap_or(chunk.len());
    if limit
        .checked_sub(frame.len())
        .is_none_or(|left| count > left)
    {
        return Err(io::Error::other("Checklist JSON frame exceeds the limit"));
    }
    frame.extend_from_slice(&chunk[..count]);
    input.consume(count + usize::from(newline.is_some()));
    Ok(if newline.is_some() {
        FrameProgress::Done
    } else {
        FrameProgress::More
    })
}

pub async fn read_value(input: &mut (impl AsyncBufRead + Unpin)) -> io::Result<Value> {
    let bytes = read_frame(input, FRAME_BYTES)
        .await?
        .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "Checklist channel closed"))?;
    decode_frame(&bytes)
}

pub async fn refresh_frame(
    next: impl Future<Output = io::Result<Option<Vec<u8>>>>,
) -> io::Result<Option<Vec<u8>>> {
    // Drain an already queued frame without waiting for an idle revoked caller.
    let mut next = pin!(next);
    poll_fn(|context| {
        Poll::Ready(match next.as_mut().poll(context) {
            Poll::Ready(frame) => frame,
            Poll::Pending => Ok(None),
        })
    })
    .await
}

pub enum RefreshRead {
    Refreshed,
    Frame(Option<Vec<u8>>),
    Cancelled(Value),
    Refused(io::Error, Option<Vec<u8>>),
}

pub async fn refresh_while_reading(
    reader: &mut (impl AsyncBufRead + Unpin),
    buffer: &mut Vec<u8>,
    refresh: impl Future<Output = io::Result<()>>,
) -> io::Result<RefreshRead> {
    let mut refresh = pin!(refresh);
    let frame = {
        let mut next = pin!(queued_request(reader, buffer));
        tokio::select! {
            biased;
            _frame = &mut next => _frame?,
            _result = &mut refresh => {
                return match _result {
                    Ok(()) => Ok(RefreshRead::Refreshed),
                    Err(error) => Ok(RefreshRead::Refused(error, refresh_frame(next).await?)),
                };
            }
        }
    };
    let Some(frame) = frame else {
        return Ok(RefreshRead::Frame(None));
    };
    refresh_with_queued_frame(reader, buffer, frame, refresh).await
}

async fn queued_request(
    reader: &mut (impl AsyncBufRead + Unpin),
    buffer: &mut Vec<u8>,
) -> io::Result<Option<Vec<u8>>> {
    while let Some(frame) = read_frame_into(reader, FRAME_BYTES, buffer).await? {
        let value = decode_frame(&frame)?;
        // A cancellation can cross a reply sent before renewal began.
        if value != cancel_request(&value["cancel_request_id"]) {
            return Ok(Some(frame));
        }
    }
    Ok(None)
}

async fn refresh_with_queued_frame(
    reader: &mut (impl AsyncBufRead + Unpin),
    buffer: &mut Vec<u8>,
    frame: Vec<u8>,
    mut refresh: std::pin::Pin<&mut impl Future<Output = io::Result<()>>>,
) -> io::Result<RefreshRead> {
    let control = tokio::select! {
        biased;
        _control = read_frame_into(reader, FRAME_BYTES, buffer) => _control?,
        _result = &mut refresh => return Ok(match _result {
            Ok(()) => RefreshRead::Frame(Some(frame)),
            Err(error) => RefreshRead::Refused(error, Some(frame)),
        }),
    };
    let Some(control) = control else {
        return Ok(RefreshRead::Frame(None));
    };
    let id = decode_frame(&frame)?["id"].clone();
    if decode_frame(&control)? != cancel_request(&id) {
        return Err(io::Error::other(
            "unexpected control during Checklist renewal",
        ));
    }
    Ok(match while_shim_idle(reader, refresh).await {
        Some(Ok(())) => RefreshRead::Cancelled(id),
        Some(Err(error)) => RefreshRead::Refused(error, Some(frame)),
        None => RefreshRead::Frame(None),
    })
}

pub fn decode_frame(bytes: &[u8]) -> io::Result<Value> {
    use checklist_domain::mcp_result_format::{MAX_MCP_DECODED_BYTES, check_decoded_json_limits};
    check_decoded_json_limits(bytes, MAX_MCP_DECODED_BYTES)
        .map_err(|_| io::Error::other("Checklist JSON frame exceeds decoded limits"))?;
    serde_json::from_slice(bytes).map_err(|_| io::Error::other("invalid Checklist JSON frame"))
}

pub async fn write_frame(output: &mut (impl AsyncWrite + Unpin), value: &Value) -> io::Result<()> {
    let mut frame = crate::mcp::result_format::write_bounded_json(value, FRAME_BYTES)?;
    frame.push(b'\n');
    output.write_all(&frame).await?;
    output.flush().await
}

const REQUEST_BUDGET: Duration = Duration::from_secs(46);
/// The maximum budget for streamed attachment transfers and workspace output.
pub const ATTACHMENT_BUDGET: Duration = Duration::from_secs(900);
const DEADLINE: &str = "broker_deadline_ms";

pub fn attachment_byte_call(request: &Value) -> bool {
    request["method"] == "tools/call"
        && request["params"]["name"] == "attachment_read"
        && matches!(
            request["params"]["arguments"]["representation"].as_str(),
            Some("original" | "preview")
        )
}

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

pub fn broker_deadline(request: &Value) -> Option<Instant> {
    let expiry = UNIX_EPOCH.checked_add(Duration::from_millis(request[DEADLINE].as_u64()?))?;
    let now = Instant::now();
    let remaining = expiry.duration_since(SystemTime::now()).ok()?;
    let budget = if attachment_byte_call(request) {
        ATTACHMENT_BUDGET
    } else {
        REQUEST_BUDGET
    };
    Some(now + remaining.min(budget))
}

pub fn cancel_request(id: &Value) -> Value {
    json!({"cancel_request_id":id})
}

/// The member that the container broker adds to a reply after which `tools/list`
/// gives other tools. The shim removes it before the client sees the reply and
/// sends one `notifications/tools/list_changed`.
pub const CATALOG_CHANGED: &str = "checklist_catalog_changed";

/// Remove the broker's catalog change mark from `reply` and report whether it was there.
pub fn take_catalog_mark(reply: &mut Value) -> bool {
    take_mark(reply, CATALOG_CHANGED)
}

/// The member that the container broker adds to the refusal of a call whose conversation proof
/// may still come (CL-820). The shim removes it, keeps the call and asks again.
pub const PROOF_PENDING: &str = "checklist_proof_pending";

/// Remove the broker's pending proof mark from `reply` and report whether it was there.
pub fn take_proof_mark(reply: &mut Value) -> bool {
    take_mark(reply, PROOF_PENDING)
}

fn take_mark(reply: &mut Value, mark: &str) -> bool {
    reply
        .as_object_mut()
        .is_some_and(|reply| reply.remove(mark).is_some())
}

pub async fn while_shim_idle<T>(
    reader: &mut (impl AsyncBufRead + Unpin),
    effect: impl Future<Output = T>,
) -> Option<T> {
    let mut effect = pin!(effect);
    // EOF or unexpected input takes priority over an in-flight exchange.
    poll_fn(|cx| {
        drop(ready!(tokio::task::coop::poll_proceed(cx)));
        if Pin::new(&mut *reader).poll_fill_buf(cx).is_ready() {
            return Poll::Ready(None);
        }
        effect.as_mut().poll(cx).map(Some)
    })
    .await
}
