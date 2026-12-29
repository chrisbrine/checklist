//! `OutboundHttp` transport helpers for `GiteaTransport`.

use checklist_integration_core as core;
use reqwest::{
    StatusCode,
    header::{HeaderMap, HeaderName, HeaderValue},
};

use crate::http::{GiteaRequest, parse_url_host};

const AGENT_HEADER: &str = concat!("checklist-integration-gitea/", env!("CARGO_PKG_VERSION"));

pub(super) async fn send_outbound(
    outbound: &std::sync::Arc<dyn core::OutboundHttp>,
    ctx: &core::EdgeRequestContext,
    host: &str,
    token: &str,
    url: String,
    req: &GiteaRequest,
) -> Result<(StatusCode, HeaderMap, Vec<u8>), core::SourceError> {
    let mut headers = vec![
        ("accept".into(), "application/json".into()),
        ("user-agent".into(), AGENT_HEADER.into()),
        ("authorization".into(), format!("token {token}")),
    ];
    if let Some(etag) = &req.if_none_match {
        headers.push(("if-none-match".into(), etag.clone()));
    }
    if req.json_body.is_some() {
        headers.push(("content-type".into(), "application/json".into()));
    }
    let mut out_req = core::OutboundHttpRequest::api(
        req.method.as_str(),
        url,
        headers,
        req.json_body.clone(),
        ctx.max_response_bytes,
        ctx.correlation_id.clone(),
    );
    out_req.configured_host = Some(host.to_owned());
    let resp = outbound.execute(out_req).await?;
    let status = StatusCode::from_u16(resp.status).unwrap_or(StatusCode::BAD_GATEWAY);
    let mut header_map = HeaderMap::with_capacity(resp.headers.len());
    for (k, v) in resp.headers {
        if let (Ok(name), Ok(val)) = (
            HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(&v),
        ) {
            header_map.append(name, val);
        }
    }
    Ok((status, header_map, resp.body))
}

pub(crate) async fn stream_attachment_outbound(
    manifest: &core::IntegrationProviderManifest,
    outbound: &std::sync::Arc<dyn core::OutboundHttp>,
    ctx: &core::EdgeRequestContext,
    (configured_host, token): (&str, &str),
    (attachment, max_bytes): (&core::ExternalAttachmentRef, u64),
    sink: &mut dyn core::AttachmentSink,
) -> Result<core::DownloadedAttachment, core::SourceError> {
    let mut headers = vec![("user-agent".into(), AGENT_HEADER.into())];
    if attachment.requires_provider_auth {
        headers.push(("authorization".into(), format!("token {token}")));
    }
    let out_req = core::OutboundHttpRequest::attachment(
        attachment.download_url.clone(),
        headers,
        max_bytes,
        Some(configured_host.to_owned()),
        ctx.correlation_id.clone(),
    );
    let host = parse_url_host(&attachment.download_url).unwrap_or_default();
    out_req.ensure_attachment_allowed(manifest, &attachment.filename, host)?;
    outbound
        .stream_attachment(out_req, &attachment.filename, sink)
        .await
}
