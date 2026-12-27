//! Bounded chunk-by-chunk response (8 MiB) and attachment (25 MiB) streaming (§8.2).

use checklist_domain::identity::Digest;
use checklist_integration_core::{
    ATTACHMENT_MAX_BYTES, AttachmentSink, DEFAULT_MAX_RESPONSE_BYTES, DownloadedAttachment,
    SourceError,
};
use futures_util::StreamExt;
use reqwest::header::CONTENT_TYPE;
use ring::digest;

use crate::error::EgressError;

pub(crate) async fn read_bounded_body(
    resp: reqwest::Response,
    max: u64,
) -> Result<Vec<u8>, EgressError> {
    read_bounded_bytes(resp, max.min(DEFAULT_MAX_RESPONSE_BYTES)).await
}

pub(crate) async fn read_bounded_bytes(
    resp: reqwest::Response,
    cap: u64,
) -> Result<Vec<u8>, EgressError> {
    if resp.content_length().is_some_and(|len| len > cap) {
        return Err(EgressError::ResponseTooLarge { max_bytes: cap });
    }
    let (mut out, mut stream) = (Vec::new(), resp.bytes_stream());
    while let Some(chunk_res) = stream.next().await {
        let chunk = chunk_res.map_err(|e| stream_err(&e))?;
        if (out.len() as u64).saturating_add(chunk.len() as u64) > cap {
            return Err(EgressError::ResponseTooLarge { max_bytes: cap });
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

pub(crate) async fn stream_attachment_response(
    resp: reqwest::Response,
    filename: &str,
    max_bytes: u64,
    sink: &mut dyn AttachmentSink,
) -> Result<DownloadedAttachment, SourceError> {
    let cap = max_bytes.min(ATTACHMENT_MAX_BYTES);
    let media_type = resp
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.split(';').next().unwrap_or(s).trim().to_owned())
        .filter(|s| !s.is_empty());
    if let Some(len) = resp.content_length()
        && len > cap
    {
        return Err(too_large(filename, cap, len));
    }
    let (mut hasher, mut written, mut stream) = (
        digest::Context::new(&digest::SHA256),
        0u64,
        resp.bytes_stream(),
    );
    while let Some(chunk_res) = stream.next().await {
        let chunk = chunk_res.map_err(|_| SourceError::ProviderUnreachable {
            status: None,
            message: "attachment download stream failed".to_owned(),
        })?;
        let next = written.saturating_add(chunk.len() as u64);
        if next > cap {
            return Err(too_large(filename, cap, next));
        }
        hasher.update(&chunk);
        sink.write_chunk(&chunk).await?;
        written = next;
    }
    sink.finish().await?;
    let sha = Digest::from_slice(hasher.finish().as_ref()).expect("SHA-256 is 32 bytes");
    Ok(DownloadedAttachment {
        filename: filename.to_owned(),
        media_type,
        bytes_written: written,
        sha256_hex: Some(sha.to_string()),
    })
}

fn stream_err(e: &reqwest::Error) -> EgressError {
    if e.is_timeout() {
        EgressError::Timeout
    } else {
        EgressError::TransportFailed
    }
}

fn too_large(filename: &str, max_bytes: u64, observed: u64) -> SourceError {
    SourceError::AttachmentTooLarge {
        filename: filename.to_owned(),
        max_bytes,
        observed_bytes: Some(observed),
    }
}
