//! Bounded attachment streaming, redirect validation and SHA-256 digesting (§4.3, §8.2).

use futures_util::StreamExt;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, LOCATION, USER_AGENT};
use reqwest::{Response, Url};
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
    Redirect { next_url: Url, same_origin: bool },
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
    let mut current_url = Url::parse(&attachment.download_url).map_err(|_| {
        SourceError::AttachmentHostDisallowed {
            filename: attachment.filename.clone(),
            host: "unknown".to_owned(),
        }
    })?;
    let mut send_auth = attachment.requires_provider_auth;
    for hop in 0..=MAX_REDIRECT_HOPS {
        let (logical_host, logical_port, transport_url) =
            validate_and_map_attachment_url(http, &attachment.filename, &current_url)?;
        let resp = send_attachment_hop(http, &transport_url, credential, send_auth).await?;
        let origin = (&current_url, logical_host.as_str(), logical_port);
        match classify_attachment_hop(resp, ctx, &attachment.filename, origin, hop).await? {
            AttachmentHop::Ready(ready) => return Ok(ready),
            AttachmentHop::Redirect {
                next_url,
                same_origin,
            } => {
                send_auth = send_auth && same_origin;
                current_url = next_url;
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
    let client = http
        .direct_client()
        .ok_or_else(|| SourceError::ProviderUnreachable {
            status: None,
            message: "Sentry direct HTTP client unavailable".to_owned(),
        })?;
    let mut req = client.get(transport_url).header(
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
    url: &Url,
) -> Result<(String, u16, String), SourceError> {
    let parsed = headers::parse_url_origin_and_path(url);
    let host = parsed
        .as_ref()
        .map(|(h, _, _)| h.clone())
        .unwrap_or_else(|| "unknown".to_owned());
    if !http.manifest.url_allowed(url.as_str(), None) {
        return Err(SourceError::AttachmentHostDisallowed {
            filename: filename.to_owned(),
            host,
        });
    }
    let Some((host, port, path_and_query)) = parsed else {
        return Err(SourceError::AttachmentHostDisallowed {
            filename: filename.to_owned(),
            host,
        });
    };
    let origin = http.resolve_origin(&host)?;
    Ok((host, port, format!("{origin}{path_and_query}")))
}

async fn classify_attachment_hop(
    resp: Response,
    ctx: &EdgeRequestContext,
    filename: &str,
    origin: (&Url, &str, u16),
    hop: usize,
) -> Result<AttachmentHop, SourceError> {
    if resp.status().is_redirection() {
        let next_url = next_redirect_url(&resp, origin.0, filename, hop)?;
        let same_origin = same_host_and_port(origin.1, origin.2, &next_url);
        return Ok(AttachmentHop::Redirect {
            next_url,
            same_origin,
        });
    }
    let ready = check_attachment_status(resp, ctx, filename).await?;
    Ok(AttachmentHop::Ready(ready))
}

fn same_host_and_port(previous_host: &str, previous_port: u16, next_url: &Url) -> bool {
    headers::parse_url_origin_and_path(next_url)
        .is_some_and(|(h, p, _)| h.eq_ignore_ascii_case(previous_host) && p == previous_port)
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

fn next_redirect_url(
    resp: &Response,
    current_url: &Url,
    filename: &str,
    hop: usize,
) -> Result<Url, SourceError> {
    if hop >= MAX_REDIRECT_HOPS {
        return Err(SourceError::ProviderUnreachable {
            status: Some(resp.status().as_u16()),
            message: format!("too many redirects downloading {filename}"),
        });
    }
    let raw = resp
        .headers()
        .get(LOCATION)
        .and_then(|v| v.to_str().ok())
        .filter(|s| !s.trim().is_empty() && !s.chars().any(|c| c.is_control() || c.is_whitespace()))
        .ok_or_else(|| SourceError::ProviderUnreachable {
            status: Some(resp.status().as_u16()),
            message: format!("redirect missing Location header for {filename}"),
        })?;
    current_url
        .join(raw)
        .map_err(|_| SourceError::ProviderUnreachable {
            status: Some(resp.status().as_u16()),
            message: format!("invalid redirect Location for {filename}"),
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
