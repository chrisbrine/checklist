//! Bounded streaming download for allowlisted GitHub attachments with redirect checks.

use checklist_integration_core::{
    AttachmentDownloadRequest, AttachmentSink, DownloadedAttachment, EdgeRequestContext,
    ExternalAttachmentRef, SourceError,
};
use futures_util::StreamExt;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, LOCATION, USER_AGENT};
use reqwest::{Response, StatusCode, Url};
use ring::digest::{Context, SHA256};

use crate::http::{GitHubHttpClient, header_str, outbound::stream_attachment_outbound};

const MAX_REDIRECT_HOPS: usize = 3;
const USER_AGENT_VALUE: &str = concat!("checklist-integration-github/", env!("CARGO_PKG_VERSION"));

/// Stream an allowlisted GitHub attachment into `sink` with redirect allowlist and byte cap checks.
pub(crate) async fn download_attachment(
    http: &GitHubHttpClient,
    ctx: &EdgeRequestContext,
    bearer_token: &str,
    request: AttachmentDownloadRequest<'_>,
    sink: &mut dyn AttachmentSink,
) -> Result<DownloadedAttachment, SourceError> {
    let filename = &request.attachment.filename;
    if let Some(declared) = request.attachment.declared_bytes
        && declared > request.max_bytes
    {
        return Err(SourceError::AttachmentTooLarge {
            filename: filename.clone(),
            max_bytes: request.max_bytes,
            observed_bytes: Some(declared),
        });
    }
    if let Some(outbound) = http.outbound() {
        return stream_attachment_outbound(
            &http.manifest,
            outbound,
            ctx,
            bearer_token,
            (request.attachment, request.max_bytes),
            sink,
        )
        .await;
    }
    let response = fetch_with_checked_redirects(
        http,
        bearer_token,
        &request.attachment.download_url,
        filename,
        request.attachment.requires_provider_auth,
    )
    .await?;
    stream_response_to_sink(response, request.attachment, request.max_bytes, sink).await
}

async fn fetch_with_checked_redirects(
    http: &GitHubHttpClient,
    bearer_token: &str,
    initial_url: &str,
    filename: &str,
    initial_auth: bool,
) -> Result<Response, SourceError> {
    let client = http
        .direct_client()
        .ok_or_else(|| SourceError::ProviderUnreachable {
            status: None,
            message: "GitHub direct HTTP client unavailable".to_owned(),
        })?;
    let mut logical_url =
        Url::parse(initial_url).map_err(|_| SourceError::AttachmentHostDisallowed {
            filename: filename.to_owned(),
            host: String::new(),
        })?;
    let mut send_auth = initial_auth;
    let mut prev_origin: Option<(String, u16)> = None;
    for _hop in 0..=MAX_REDIRECT_HOPS {
        let (target_url, host, port) = http
            .resolve_attachment_target(&logical_url)
            .map_err(|err| replace_disallowed_filename(err, filename))?;
        if prev_origin
            .as_ref()
            .is_some_and(|(prev_h, prev_p)| !prev_h.eq_ignore_ascii_case(&host) || *prev_p != port)
        {
            send_auth = false;
        }
        let mut req = client.get(&target_url).header(USER_AGENT, USER_AGENT_VALUE);
        if send_auth {
            req = req.header(AUTHORIZATION, format!("Bearer {bearer_token}"));
        }
        let resp = req
            .send()
            .await
            .map_err(|err| SourceError::ProviderUnreachable {
                status: None,
                message: format!("attachment download failed for {filename}: {err}"),
            })?;
        if let Some(next_loc) = redirect_location(&resp) {
            let next_url =
                logical_url
                    .join(&next_loc)
                    .map_err(|_| SourceError::AttachmentHostDisallowed {
                        filename: filename.to_owned(),
                        host: host.clone(),
                    })?;
            prev_origin = Some((host, port));
            logical_url = next_url;
            continue;
        }
        return check_download_status(resp, filename);
    }
    Err(SourceError::AttachmentHostDisallowed {
        filename: filename.to_owned(),
        host: logical_url.host_str().unwrap_or_default().to_owned(),
    })
}

fn redirect_location(resp: &Response) -> Option<String> {
    if !resp.status().is_redirection() {
        return None;
    }
    header_str(resp.headers(), LOCATION.as_str())
        .filter(|s| !s.trim().is_empty() && !s.chars().any(|c| c.is_control() || c.is_whitespace()))
        .map(ToOwned::to_owned)
}

fn check_download_status(resp: Response, filename: &str) -> Result<Response, SourceError> {
    let status = resp.status();
    let code = status.as_u16();
    match status {
        s if s.is_success() => Ok(resp),
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::NOT_FOUND => {
            Err(SourceError::AttachmentAccessDenied {
                filename: filename.to_owned(),
                message: format!("GitHub attachment access denied (HTTP {code})"),
            })
        }
        _ => Err(SourceError::ProviderUnreachable {
            status: Some(code),
            message: format!("GitHub attachment upstream error (HTTP {code})"),
        }),
    }
}

fn replace_disallowed_filename(err: SourceError, filename: &str) -> SourceError {
    match err {
        SourceError::AttachmentHostDisallowed { host, .. } => {
            SourceError::AttachmentHostDisallowed {
                filename: filename.to_owned(),
                host,
            }
        }
        other => other,
    }
}

async fn stream_response_to_sink(
    response: Response,
    attachment: &ExternalAttachmentRef,
    max_bytes: u64,
    sink: &mut dyn AttachmentSink,
) -> Result<DownloadedAttachment, SourceError> {
    if let Some(len) = response.content_length()
        && len > max_bytes
    {
        return Err(SourceError::AttachmentTooLarge {
            filename: attachment.filename.clone(),
            max_bytes,
            observed_bytes: Some(len),
        });
    }
    let media_type = header_str(response.headers(), CONTENT_TYPE.as_str())
        .map(|v| v.split(';').next().unwrap_or(v).trim().to_owned())
        .or_else(|| attachment.media_type.clone());
    let mut stream = response.bytes_stream();
    let mut hasher = Context::new(&SHA256);
    let mut bytes_written = 0u64;
    while let Some(chunk_res) = stream.next().await {
        let chunk = chunk_res.map_err(|err| SourceError::ProviderUnreachable {
            status: None,
            message: format!("attachment stream error for {}: {err}", attachment.filename),
        })?;
        bytes_written = bytes_written.saturating_add(chunk.len() as u64);
        if bytes_written > max_bytes {
            return Err(SourceError::AttachmentTooLarge {
                filename: attachment.filename.clone(),
                max_bytes,
                observed_bytes: Some(bytes_written),
            });
        }
        hasher.update(&chunk);
        sink.write_chunk(&chunk).await?;
    }
    sink.finish().await?;
    let digest = hasher.finish();
    Ok(DownloadedAttachment {
        filename: attachment.filename.clone(),
        media_type,
        bytes_written,
        sha256_hex: Some(encode_lower_hex(digest.as_ref())),
    })
}

fn encode_lower_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(hex_lower(byte >> 4));
        out.push(hex_lower(byte & 0x0f));
    }
    out
}

const fn hex_lower(nibble: u8) -> char {
    match nibble {
        0..=9 => (b'0' + nibble) as char,
        _ => (b'a' + (nibble - 10)) as char,
    }
}
