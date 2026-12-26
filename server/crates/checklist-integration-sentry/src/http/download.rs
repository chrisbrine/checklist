//! Bounded attachment streaming, redirect validation and SHA-256 digesting (§4.3, §8.2).

use futures_util::StreamExt;
use reqwest::Response;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, LOCATION, USER_AGENT};
use ring::digest::{Context as Sha256Context, SHA256};

use checklist_integration_core::{
    AttachmentSink, DownloadedAttachment, EdgeRequestContext, ExternalAttachmentRef,
    ResolvedCredential, SourceError,
};

use crate::http::{SentryHttp, errors, headers, read_bounded_bytes};
use crate::manifest::SENTRY_ADAPTER_VERSION;

const MAX_REDIRECT_HOPS: usize = 3;

enum AttachmentHop {
    Ready(Response),
    Redirect { next_url: String, same_origin: bool },
}

pub(super) async fn stream_attachment(
    http: &SentryHttp,
    ctx: &EdgeRequestContext,
    credential: &ResolvedCredential,
    attachment: &ExternalAttachmentRef,
    max_bytes: u64,
    sink: &mut dyn AttachmentSink,
) -> Result<DownloadedAttachment, SourceError> {
    let resp = fetch_attachment_response(http, ctx, credential, attachment).await?;
    check_content_length(&resp, &attachment.filename, max_bytes)?;
    let media_type = resp
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(ToOwned::to_owned)
        .or_else(|| attachment.media_type.clone());
    let (written, sha256_hex) = stream_to_sink(resp, &attachment.filename, max_bytes, sink).await?;
    Ok(DownloadedAttachment {
        filename: attachment.filename.clone(),
        media_type,
        bytes_written: written,
        sha256_hex: Some(sha256_hex),
    })
}

async fn fetch_attachment_response(
    http: &SentryHttp,
    ctx: &EdgeRequestContext,
    credential: &ResolvedCredential,
    attachment: &ExternalAttachmentRef,
) -> Result<Response, SourceError> {
    let mut current_logical = attachment.download_url.clone();
    let mut send_auth = attachment.requires_provider_auth;
    for hop in 0..=MAX_REDIRECT_HOPS {
        let (logical_host, transport_url) =
            validate_and_map_attachment_url(http, &attachment.filename, &current_logical)?;
        let resp = send_attachment_hop(http, &transport_url, credential, send_auth).await?;
        match classify_attachment_hop(resp, ctx, &attachment.filename, &logical_host, hop).await? {
            AttachmentHop::Ready(ready) => return Ok(ready),
            AttachmentHop::Redirect {
                next_url,
                same_origin,
            } => {
                send_auth = send_auth && same_origin;
                current_logical = next_url;
            }
        }
    }
    Err(SourceError::ProviderUnreachable {
        status: None,
        message: format!("too many redirects downloading {}", attachment.filename),
    })
}

async fn send_attachment_hop(
    http: &SentryHttp,
    transport_url: &str,
    credential: &ResolvedCredential,
    send_auth: bool,
) -> Result<Response, SourceError> {
    let mut req = http.client.get(transport_url).header(
        USER_AGENT,
        format!("checklist-integration-sentry/{SENTRY_ADAPTER_VERSION}"),
    );
    if send_auth {
        req = req.header(AUTHORIZATION, format!("Bearer {}", credential.secret()));
    }
    req.send()
        .await
        .map_err(|err| SourceError::ProviderUnreachable {
            status: err.status().map(|s| s.as_u16()),
            message: format!("Sentry attachment download failed: {err}"),
        })
}

fn validate_and_map_attachment_url(
    http: &SentryHttp,
    filename: &str,
    url: &str,
) -> Result<(String, String), SourceError> {
    let host = headers::extract_url_host(url)
        .unwrap_or("unknown")
        .to_ascii_lowercase();
    if !http.manifest.url_allowed(url, None) {
        return Err(SourceError::AttachmentHostDisallowed {
            filename: filename.to_owned(),
            host,
        });
    }
    let path_and_query = headers::extract_url_path_and_query(url);
    let origin = http.resolve_origin(&host)?;
    Ok((host, format!("{origin}{path_and_query}")))
}

async fn classify_attachment_hop(
    resp: Response,
    ctx: &EdgeRequestContext,
    filename: &str,
    logical_host: &str,
    hop: usize,
) -> Result<AttachmentHop, SourceError> {
    if resp.status().is_redirection() {
        let next_url = next_redirect_url(&resp, filename, hop)?;
        let same_origin = same_host(logical_host, &next_url);
        return Ok(AttachmentHop::Redirect {
            next_url,
            same_origin,
        });
    }
    let ready = check_attachment_status(resp, ctx, filename).await?;
    Ok(AttachmentHop::Ready(ready))
}

fn same_host(previous_host: &str, next_url: &str) -> bool {
    headers::extract_url_host(next_url)
        .is_some_and(|next_host| next_host.eq_ignore_ascii_case(previous_host))
}

async fn check_attachment_status(
    resp: Response,
    ctx: &EdgeRequestContext,
    filename: &str,
) -> Result<Response, SourceError> {
    let status = resp.status();
    if status.is_success() {
        return Ok(resp);
    }
    let hdrs = resp.headers().clone();
    let body = read_bounded_bytes(resp, 64 * 1024)
        .await
        .unwrap_or_default();
    Err(errors::map_attachment_http_error(
        status,
        &hdrs,
        &body,
        ctx.observed_at,
        filename,
    ))
}

fn next_redirect_url(resp: &Response, filename: &str, hop: usize) -> Result<String, SourceError> {
    if hop >= MAX_REDIRECT_HOPS {
        return Err(SourceError::ProviderUnreachable {
            status: Some(resp.status().as_u16()),
            message: format!("too many redirects downloading {filename}"),
        });
    }
    resp.headers()
        .get(LOCATION)
        .and_then(|v| v.to_str().ok())
        .map(ToOwned::to_owned)
        .ok_or_else(|| SourceError::ProviderUnreachable {
            status: Some(resp.status().as_u16()),
            message: format!("redirect missing Location header for {filename}"),
        })
}

fn check_content_length(
    resp: &Response,
    filename: &str,
    max_bytes: u64,
) -> Result<(), SourceError> {
    if let Some(len) = resp.content_length()
        && len > max_bytes
    {
        return Err(SourceError::AttachmentTooLarge {
            filename: filename.to_owned(),
            max_bytes,
            observed_bytes: Some(len),
        });
    }
    Ok(())
}

async fn stream_to_sink(
    resp: Response,
    filename: &str,
    max_bytes: u64,
    sink: &mut dyn AttachmentSink,
) -> Result<(u64, String), SourceError> {
    let mut stream = resp.bytes_stream();
    let mut written: u64 = 0;
    let mut hasher = Sha256Context::new(&SHA256);
    while let Some(chunk_res) = stream.next().await {
        let chunk = chunk_res.map_err(|err| SourceError::ProviderUnreachable {
            status: None,
            message: format!("error reading attachment stream for {filename}: {err}"),
        })?;
        let next_total = written.saturating_add(chunk.len() as u64);
        if next_total > max_bytes {
            return Err(SourceError::AttachmentTooLarge {
                filename: filename.to_owned(),
                max_bytes,
                observed_bytes: Some(next_total),
            });
        }
        sink.write_chunk(&chunk).await?;
        hasher.update(&chunk);
        written = next_total;
    }
    sink.finish().await?;
    Ok((written, hex_encode(hasher.finish().as_ref())))
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}
