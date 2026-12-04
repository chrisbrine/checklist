use crate::commands::FRAME_BYTES;
use serde_json::Value;
use std::{future::poll_fn, io, pin::pin, task::Poll};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};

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

pub(super) async fn refresh_frame(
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
