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

/// Read a bounded upstream API response body capped at `min(max_bytes, 8 MiB)`.
pub(crate) async fn read_bounded_body(
    response: reqwest::Response,
    max_bytes: u64,
) -> Result<Vec<u8>, EgressError> {
    read_bounded_bytes(response, max_bytes.min(DEFAULT_MAX_RESPONSE_BYTES)).await
}

/// Read an HTTP response body stream enforcing `cap` bytes while streaming chunks.
pub(crate) async fn read_bounded_bytes(
    response: reqwest::Response,
    cap: u64,
) -> Result<Vec<u8>, EgressError> {
    if response.content_length().is_some_and(|len| len > cap) {
        return Err(EgressError::ResponseTooLarge { max_bytes: cap });
    }
    let mut out = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk_res) = stream.next().await {
        let chunk = chunk_res.map_err(|err| classify_stream_err(&err))?;
        let next_total = (out.len() as u64).saturating_add(chunk.len() as u64);
        if next_total > cap {
            return Err(EgressError::ResponseTooLarge { max_bytes: cap });
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

/// Stream an upstream attachment directly into `sink` capped at `min(max_bytes, 25 MiB)`
/// without buffering the entire payload in memory.
pub(crate) async fn stream_attachment_response(
    response: reqwest::Response,
    filename: &str,
    max_bytes: u64,
    sink: &mut dyn AttachmentSink,
) -> Result<DownloadedAttachment, SourceError> {
    let cap = max_bytes.min(ATTACHMENT_MAX_BYTES);
    let media_type = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(|s| s.split(';').next().unwrap_or(s).trim().to_owned())
        .filter(|s| !s.is_empty());
    if let Some(declared) = response.content_length()
        && declared > cap
    {
        return Err(SourceError::AttachmentTooLarge {
            filename: filename.to_owned(),
            max_bytes: cap,
            observed_bytes: Some(declared),
        });
    }
    let mut hasher = digest::Context::new(&digest::SHA256);
    let mut bytes_written: u64 = 0;
    let mut stream = response.bytes_stream();
    while let Some(chunk_res) = stream.next().await {
        let chunk = chunk_res.map_err(|_| SourceError::ProviderUnreachable {
            status: None,
            message: "attachment download stream failed".to_owned(),
        })?;
        let next_total = bytes_written.saturating_add(chunk.len() as u64);
        if next_total > cap {
            return Err(SourceError::AttachmentTooLarge {
                filename: filename.to_owned(),
                max_bytes: cap,
                observed_bytes: Some(next_total),
            });
        }
        hasher.update(&chunk);
        sink.write_chunk(&chunk).await?;
        bytes_written = next_total;
    }
    sink.finish().await?;
    let sha = hasher.finish();
    let digest = Digest::from_slice(sha.as_ref()).expect("SHA-256 is 32 bytes");
    Ok(DownloadedAttachment {
        filename: filename.to_owned(),
        media_type,
        bytes_written,
        sha256_hex: Some(digest.to_string()),
    })
}

fn classify_stream_err(err: &reqwest::Error) -> EgressError {
    if err.is_timeout() {
        EgressError::Timeout
    } else {
        EgressError::TransportFailed
    }
}
