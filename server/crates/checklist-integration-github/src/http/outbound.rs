//! `OutboundHttp` transport helpers for `GitHubHttpClient`.

use std::sync::Arc;

use checklist_integration_core::{
    AttachmentSink, DownloadedAttachment, EdgeRequestContext, ExternalAttachmentRef,
    IntegrationProviderManifest, OutboundHttp, OutboundHttpRequest, SourceError,
};
use reqwest::StatusCode;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};

use crate::http::{ApiRequest, extract_https_host};
use crate::manifest::GITHUB_API_VERSION;

const UA: &str = concat!("checklist-integration-github/", env!("CARGO_PKG_VERSION"));

pub(super) async fn send_outbound_api(
    outbound: &Arc<dyn OutboundHttp>,
    ctx: &EdgeRequestContext,
    url: String,
    req: &ApiRequest<'_>,
) -> Result<(StatusCode, HeaderMap, Vec<u8>), SourceError> {
    let mut headers = vec![
        ("accept".into(), "application/vnd.github+json".into()),
        ("x-github-api-version".into(), GITHUB_API_VERSION.into()),
        ("user-agent".into(), UA.into()),
    ];
    if let Some(token) = req.bearer_token {
        headers.push(("authorization".into(), format!("Bearer {token}")));
    }
    if let Some(etag) = req.if_none_match {
        headers.push(("if-none-match".into(), etag.to_owned()));
    }
    if req.json_body.is_some() {
        headers.push(("content-type".into(), "application/json".into()));
    }
    let out_req = OutboundHttpRequest::api(
        req.method.as_str(),
        url,
        headers,
        req.json_body.clone(),
        ctx.max_response_bytes,
        ctx.correlation_id.clone(),
    );
    let resp = outbound.execute(out_req).await?;
    let status = StatusCode::from_u16(resp.status).unwrap_or(StatusCode::BAD_GATEWAY);
    let map = resp
        .headers
        .into_iter()
        .filter_map(|(k, v)| {
            Some((
                HeaderName::from_bytes(k.as_bytes()).ok()?,
                HeaderValue::from_str(&v).ok()?,
            ))
        })
        .collect();
    Ok((status, map, resp.body))
}

pub(crate) async fn stream_attachment_outbound(
    manifest: &IntegrationProviderManifest,
    outbound: &Arc<dyn OutboundHttp>,
    ctx: &EdgeRequestContext,
    bearer_token: &str,
    (attachment, max_bytes): (&ExternalAttachmentRef, u64),
    sink: &mut dyn AttachmentSink,
) -> Result<DownloadedAttachment, SourceError> {
    let mut headers = vec![("user-agent".into(), UA.into())];
    if attachment.requires_provider_auth {
        headers.push(("authorization".into(), format!("Bearer {bearer_token}")));
    }
    let out_req = OutboundHttpRequest::attachment(
        attachment.download_url.clone(),
        headers,
        max_bytes,
        None,
        ctx.correlation_id.clone(),
    );
    let host = extract_https_host(&attachment.download_url).unwrap_or_default();
    out_req.ensure_attachment_allowed(manifest, &attachment.filename, host)?;
    outbound
        .stream_attachment(out_req, &attachment.filename, sink)
        .await
}
