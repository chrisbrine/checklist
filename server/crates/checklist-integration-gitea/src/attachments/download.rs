//! Bounded streaming Gitea attachment downloads with allowlisted redirect checks (§4.3, §8.2).

use checklist_integration_core as core;
use futures_util::StreamExt as _;
use reqwest::{Response, StatusCode, header};
use ring::digest;

use crate::http::{GiteaTransport, parse_url_host, read_header};

const MAX_REDIRECTS: usize = 3;
const DOWNLOAD_USER_AGENT: &str =
    concat!("checklist-integration-gitea/", env!("CARGO_PKG_VERSION"));

/// Stream one allowlisted Gitea attachment into `sink` under strict host and byte caps.
pub(crate) async fn stream_gitea_attachment(
    transport: &GiteaTransport,
    configured_host: &str,
    token: &str,
    request: core::AttachmentDownloadRequest<'_>,
    sink: &mut dyn core::AttachmentSink,
) -> Result<core::DownloadedAttachment, core::SourceError> {
    let name = &request.attachment.filename;
    if let Some(declared) = request.attachment.declared_bytes
        && declared > request.max_bytes
    {
        return Err(core::SourceError::AttachmentTooLarge {
            filename: name.clone(),
            max_bytes: request.max_bytes,
            observed_bytes: Some(declared),
        });
    }
    let response = fetch_attachment_following_allowlisted_redirects(
        transport,
        configured_host,
        token,
        request.attachment,
    )
    .await?;
    pipe_response_into_sink(response, request.attachment, request.max_bytes, sink).await
}

async fn fetch_attachment_following_allowlisted_redirects(
    transport: &GiteaTransport,
    configured_host: &str,
    token: &str,
    attachment: &core::ExternalAttachmentRef,
) -> Result<Response, core::SourceError> {
    let mut current_url = attachment.download_url.clone();
    let mut attach_token = attachment.requires_provider_auth;
    let mut last_host: Option<String> = None;
    for _ in 0..=MAX_REDIRECTS {
        let (wired_url, host) = transport.resolve_attachment_url(
            configured_host,
            &current_url,
            &attachment.filename,
        )?;
        if last_host.as_deref().is_some_and(|prev| prev != host) {
            attach_token = false;
        }
        let mut req = transport
            .client()
            .get(&wired_url)
            .header(header::USER_AGENT, DOWNLOAD_USER_AGENT);
        if attach_token {
            req = req.header(header::AUTHORIZATION, format!("token {token}"));
        }
        let resp = req
            .send()
            .await
            .map_err(|err| core::SourceError::ProviderUnreachable {
                status: None,
                message: format!(
                    "Gitea attachment request failed for {}: {err}",
                    attachment.filename
                ),
            })?;
        if let Some(next_url) = extract_redirect_target(&resp) {
            last_host = Some(host);
            current_url = next_url;
            continue;
        }
        return verify_attachment_status(resp, &attachment.filename);
    }
    Err(core::SourceError::AttachmentHostDisallowed {
        filename: attachment.filename.clone(),
        host: parse_url_host(&current_url).unwrap_or_default(),
    })
}

fn extract_redirect_target(resp: &Response) -> Option<String> {
    if !resp.status().is_redirection() {
        return None;
    }
    read_header(resp.headers(), header::LOCATION.as_str()).map(ToOwned::to_owned)
}

fn verify_attachment_status(resp: Response, filename: &str) -> Result<Response, core::SourceError> {
    let code = resp.status();
    match code {
        s if s.is_success() => Ok(resp),
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::NOT_FOUND => {
            Err(core::SourceError::AttachmentAccessDenied {
                filename: filename.to_owned(),
                message: format!("Gitea attachment access denied (HTTP {})", code.as_u16()),
            })
        }
        _ => Err(core::SourceError::ProviderUnreachable {
            status: Some(code.as_u16()),
            message: format!("Gitea attachment HTTP error {}", code.as_u16()),
        }),
    }
}

async fn pipe_response_into_sink(
    resp: Response,
    attachment: &core::ExternalAttachmentRef,
    max_bytes: u64,
    sink: &mut dyn core::AttachmentSink,
) -> Result<core::DownloadedAttachment, core::SourceError> {
    if let Some(length) = resp.content_length()
        && length > max_bytes
    {
        return Err(core::SourceError::AttachmentTooLarge {
            filename: attachment.filename.clone(),
            max_bytes,
            observed_bytes: Some(length),
        });
    }
    let media_type = read_header(resp.headers(), header::CONTENT_TYPE.as_str())
        .map(|val| val.split(';').next().unwrap_or(val).trim().to_owned())
        .filter(|val| !val.is_empty())
        .or_else(|| attachment.media_type.clone());
    let mut stream = resp.bytes_stream();
    let mut sha256 = digest::Context::new(&digest::SHA256);
    let mut written = 0u64;
    while let Some(chunk_result) = stream.next().await {
        let bytes = chunk_result.map_err(|err| core::SourceError::ProviderUnreachable {
            status: None,
            message: format!(
                "Gitea attachment stream failed for {}: {err}",
                attachment.filename
            ),
        })?;
        written = written.saturating_add(bytes.len() as u64);
        if written > max_bytes {
            return Err(core::SourceError::AttachmentTooLarge {
                filename: attachment.filename.clone(),
                max_bytes,
                observed_bytes: Some(written),
            });
        }
        sha256.update(&bytes);
        sink.write_chunk(&bytes).await?;
    }
    sink.finish().await?;
    let digest = sha256.finish();
    Ok(core::DownloadedAttachment {
        filename: attachment.filename.clone(),
        media_type,
        bytes_written: written,
        sha256_hex: Some(to_lower_hex(digest.as_ref())),
    })
}

fn to_lower_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut hex = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        hex.push(char::from(DIGITS[(byte >> 4) as usize]));
        hex.push(char::from(DIGITS[(byte & 0x0f) as usize]));
    }
    hex
}
