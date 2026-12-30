//! `OutboundHttp` transport helpers for `GiteaTransport`.

use checklist_integration_core as core;
use core::{OutboundAttachment, ProviderHttp};
use reqwest::{
    StatusCode,
    header::{HeaderMap, HeaderName, HeaderValue},
};

use crate::http::GiteaRequest;

const AGENT_HEADER: &str = concat!("checklist-integration-gitea/", env!("CARGO_PKG_VERSION"));

pub(super) async fn send_outbound(
    outbound: &std::sync::Arc<dyn core::OutboundHttp>,
    ctx: &core::EdgeRequestContext,
    host: &str,
    token: &str,
    url: String,
    req: &GiteaRequest,
) -> Result<(StatusCode, HeaderMap, Vec<u8>), core::SourceError> {
    let headers = ProviderHttp::build_api_headers(
        vec![
            ("accept".into(), "application/json".into()),
            ("user-agent".into(), AGENT_HEADER.into()),
        ],
        Some(format!("token {token}")),
        req.if_none_match.as_deref(),
        req.json_body.is_some(),
    );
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
    ProviderHttp::stream_attachment_outbound(
        OutboundAttachment {
            manifest,
            outbound: outbound.as_ref(),
            ctx,
            user_agent: AGENT_HEADER,
            auth_header: Some(format!("token {token}")),
            configured_host: Some(configured_host),
            attachment,
            max_bytes,
        },
        sink,
    )
    .await
}
