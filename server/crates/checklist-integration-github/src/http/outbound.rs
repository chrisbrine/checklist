//! `OutboundHttp` transport helpers for `GitHubHttpClient`.

use std::sync::Arc;

use checklist_integration_core::{
    AttachmentSink, DownloadedAttachment, EdgeRequestContext, ExternalAttachmentRef,
    IntegrationProviderManifest, OutboundAttachment, OutboundHttp, OutboundHttpRequest,
    ProviderHttp, SourceError,
};
use reqwest::StatusCode;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};

use crate::http::ApiRequest;
use crate::manifest::GITHUB_API_VERSION;

const UA: &str = concat!("checklist-integration-github/", env!("CARGO_PKG_VERSION"));

pub(super) async fn send_outbound_api(
    outbound: &Arc<dyn OutboundHttp>,
    ctx: &EdgeRequestContext,
    url: String,
    req: &ApiRequest<'_>,
) -> Result<(StatusCode, HeaderMap, Vec<u8>), SourceError> {
    let headers = ProviderHttp::build_api_headers(
        vec![
            ("accept".into(), "application/vnd.github+json".into()),
            ("x-github-api-version".into(), GITHUB_API_VERSION.into()),
            ("user-agent".into(), UA.into()),
        ],
        req.bearer_token.map(|t| format!("Bearer {t}")),
        req.if_none_match,
        req.json_body.is_some(),
    );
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
    ProviderHttp::stream_attachment_outbound(
        OutboundAttachment {
            manifest,
            outbound: outbound.as_ref(),
            ctx,
            user_agent: UA,
            auth_header: Some(format!("Bearer {bearer_token}")),
            configured_host: None,
            attachment,
            max_bytes,
        },
        sink,
    )
    .await
}
