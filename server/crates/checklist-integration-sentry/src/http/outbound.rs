//! Direct and `OutboundHttp` transport helpers for `SentryHttp`.

use std::sync::Arc;

use checklist_integration_core::{
    AttachmentSink, DownloadedAttachment, EdgeRequestContext, ExternalAttachmentRef,
    IntegrationProviderManifest, OutboundHttp, OutboundHttpRequest, ResolvedCredential,
    SourceError,
};
use futures_util::StreamExt;
use reqwest::header::{self, HeaderMap, HeaderName, HeaderValue};
use reqwest::{Client, Method, Response, StatusCode};

use crate::http::headers;
use crate::manifest::SENTRY_ADAPTER_VERSION;

pub(super) async fn send_direct(
    client: &Client,
    ctx: &EdgeRequestContext,
    credential: &ResolvedCredential,
    req_parts: (Method, &str, Option<Vec<u8>>),
) -> Result<(StatusCode, HeaderMap, Vec<u8>), SourceError> {
    let mut req = client
        .request(req_parts.0, req_parts.1)
        .header(
            header::AUTHORIZATION,
            format!("Bearer {}", credential.secret()),
        )
        .header(header::ACCEPT, "application/json")
        .header(
            header::USER_AGENT,
            format!("checklist-integration-sentry/{SENTRY_ADAPTER_VERSION}"),
        );
    if let Some(bytes) = req_parts.2 {
        req = req
            .header(header::CONTENT_TYPE, "application/json")
            .body(bytes);
    }
    let resp = req
        .send()
        .await
        .map_err(|err| SourceError::ProviderUnreachable {
            status: err.status().map(|s| s.as_u16()),
            message: format!("Sentry request failed: {err}"),
        })?;
    let (status, headers) = (resp.status(), resp.headers().clone());
    let bytes = read_bounded_bytes(resp, ctx.max_response_bytes).await?;
    Ok((status, headers, bytes))
}

pub(super) fn parse_sentry_ca_pem(pem: &[u8]) -> Result<Vec<reqwest::Certificate>, SourceError> {
    let certs =
        reqwest::Certificate::from_pem_bundle(pem).map_err(|err| SourceError::InvalidInput {
            field: "public_ca_pem",
            message: format!("invalid Sentry public CA bundle: {err}"),
        })?;
    if certs.is_empty() {
        return Err(SourceError::InvalidInput {
            field: "public_ca_pem",
            message: "Sentry public CA bundle has no certificates".to_owned(),
        });
    }
    Ok(certs)
}

pub(in crate::http) async fn read_bounded_bytes(
    resp: Response,
    max_bytes: u64,
) -> Result<Vec<u8>, SourceError> {
    let cap = max_bytes.max(1);
    let mut stream = resp.bytes_stream();
    let mut buf = Vec::new();
    while let Some(chunk_res) = stream.next().await {
        let chunk = chunk_res.map_err(|err| SourceError::ProviderUnreachable {
            status: None,
            message: format!("failed to read Sentry response body: {err}"),
        })?;
        let next_len = (buf.len() as u64).saturating_add(chunk.len() as u64);
        if next_len > cap {
            return Err(SourceError::ProviderUnreachable {
                status: Some(StatusCode::PAYLOAD_TOO_LARGE.as_u16()),
                message: format!("Sentry response exceeded {cap} byte cap"),
            });
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

pub(super) async fn send_outbound(
    outbound: &Arc<dyn OutboundHttp>,
    ctx: &EdgeRequestContext,
    credential: &ResolvedCredential,
    req_parts: (Method, String, Option<Vec<u8>>),
) -> Result<(StatusCode, HeaderMap, Vec<u8>), SourceError> {
    let mut hdrs = vec![
        (
            "authorization".into(),
            format!("Bearer {}", credential.secret()),
        ),
        ("accept".into(), "application/json".into()),
        (
            "user-agent".into(),
            format!("checklist-integration-sentry/{SENTRY_ADAPTER_VERSION}"),
        ),
    ];
    if req_parts.2.is_some() {
        hdrs.push(("content-type".into(), "application/json".into()));
    }
    let req = OutboundHttpRequest::api(
        req_parts.0.as_str(),
        req_parts.1,
        hdrs,
        req_parts.2,
        ctx.max_response_bytes,
        ctx.correlation_id.clone(),
    );
    let resp = outbound.execute(req).await?;
    let status = StatusCode::from_u16(resp.status).unwrap_or(StatusCode::BAD_GATEWAY);
    let mut headers = HeaderMap::new();
    for (k, v) in resp.headers {
        if let (Ok(n), Ok(val)) = (
            HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(&v),
        ) {
            headers.append(n, val);
        }
    }
    Ok((status, headers, resp.body))
}

pub(super) async fn stream_attachment_outbound(
    manifest: &IntegrationProviderManifest,
    outbound: &Arc<dyn OutboundHttp>,
    ctx: &EdgeRequestContext,
    credential: &ResolvedCredential,
    target: (&ExternalAttachmentRef, u64),
    sink: &mut dyn AttachmentSink,
) -> Result<DownloadedAttachment, SourceError> {
    let (attachment, max_bytes) = target;
    let host =
        headers::extract_url_host(&attachment.download_url).unwrap_or_else(|| "unknown".into());
    if !manifest.url_allowed(&attachment.download_url, None) {
        return Err(SourceError::AttachmentHostDisallowed {
            filename: attachment.filename.clone(),
            host,
        });
    }
    let mut hdrs = vec![(
        header::USER_AGENT.as_str().into(),
        format!("checklist-integration-sentry/{SENTRY_ADAPTER_VERSION}"),
    )];
    if attachment.requires_provider_auth {
        hdrs.push((
            header::AUTHORIZATION.as_str().into(),
            format!("Bearer {}", credential.secret()),
        ));
    }
    let req = OutboundHttpRequest::attachment(
        attachment.download_url.clone(),
        hdrs,
        max_bytes,
        None,
        ctx.correlation_id.clone(),
    );
    outbound
        .stream_attachment(req, &attachment.filename, sink)
        .await
}
