//! Bounded HTTP client wrapper and GitHub REST request execution.

mod direct;
mod errors;
pub(crate) mod outbound;

use std::sync::Arc;

use checklist_integration_core::{
    EdgeRequestContext, IntegrationProviderManifest, OutboundHttp, SourceError,
};
use reqwest::header::HeaderMap;
use reqwest::{Client, Method, StatusCode};
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::source::GitHubClientConfig;

pub(crate) use errors::{
    encode_query_string, extract_https_host, header_str, parse_github_expiration_header,
    parse_link_next_page,
};

#[derive(Clone, Debug)]
pub(crate) enum NotFoundKind {
    Item(String),
    Scope(String),
    Installation,
    OptionalResource,
}

pub(crate) struct ApiRequest<'a> {
    pub(crate) method: Method,
    pub(crate) path_and_query: String,
    pub(crate) bearer_token: Option<&'a str>,
    pub(crate) if_none_match: Option<&'a str>,
    pub(crate) json_body: Option<Vec<u8>>,
    pub(crate) not_found: NotFoundKind,
}

pub(crate) struct ApiResponse {
    pub(crate) status: StatusCode,
    pub(crate) headers: HeaderMap,
    pub(crate) body: Vec<u8>,
}

enum GitHubTransport {
    Direct(Client),
    Outbound(Arc<dyn OutboundHttp>),
}

pub(crate) struct GitHubHttpClient {
    transport: GitHubTransport,
    pub(crate) api_base_url: String,
    pub(crate) attachment_base_url: Option<String>,
    pub(crate) manifest: IntegrationProviderManifest,
}

impl GitHubHttpClient {
    pub(crate) fn new(
        config: GitHubClientConfig,
        manifest: IntegrationProviderManifest,
    ) -> Result<Self, SourceError> {
        let client = direct::build_direct_client(&config)?;
        Ok(Self::from_transport(
            config,
            GitHubTransport::Direct(client),
            manifest,
        ))
    }

    pub(crate) fn with_outbound(
        config: GitHubClientConfig,
        outbound: Arc<dyn OutboundHttp>,
        manifest: IntegrationProviderManifest,
    ) -> Self {
        Self::from_transport(config, GitHubTransport::Outbound(outbound), manifest)
    }

    fn from_transport(
        config: GitHubClientConfig,
        transport: GitHubTransport,
        manifest: IntegrationProviderManifest,
    ) -> Self {
        Self {
            transport,
            api_base_url: config.api_base_url.trim_end_matches('/').to_owned(),
            attachment_base_url: config
                .attachment_base_url
                .map(|url| url.trim_end_matches('/').to_owned()),
            manifest,
        }
    }

    pub(crate) fn direct_client(&self) -> Option<&Client> {
        match &self.transport {
            GitHubTransport::Direct(client) => Some(client),
            GitHubTransport::Outbound(_) => None,
        }
    }

    pub(crate) fn outbound(&self) -> Option<&Arc<dyn OutboundHttp>> {
        match &self.transport {
            GitHubTransport::Outbound(outbound) => Some(outbound),
            GitHubTransport::Direct(_) => None,
        }
    }

    pub(crate) async fn send_api(
        &self,
        ctx: &EdgeRequestContext,
        req: ApiRequest<'_>,
    ) -> Result<ApiResponse, SourceError> {
        let url = format!("{}{}", self.api_base_url, req.path_and_query);
        let (status, headers, body) = match &self.transport {
            GitHubTransport::Direct(client) => {
                direct::send_direct_api(client, ctx, &url, &req).await?
            }
            GitHubTransport::Outbound(outbound) => {
                outbound::send_outbound_api(outbound, ctx, url, &req).await?
            }
        };
        classify_api_response(ctx, status, headers, body, &req.not_found)
    }

    pub(crate) fn parse_json<T: DeserializeOwned>(body: &[u8]) -> Result<T, SourceError> {
        serde_json::from_slice(body).map_err(|err| SourceError::ProviderUnreachable {
            status: None,
            message: format!("invalid GitHub JSON payload: {err}"),
        })
    }

    pub(crate) fn parse_json_with_raw<T: DeserializeOwned>(
        body: &[u8],
    ) -> Result<(T, Value), SourceError> {
        let raw: Value = Self::parse_json(body)?;
        let value = T::deserialize(&raw).map_err(|err| SourceError::ProviderUnreachable {
            status: None,
            message: format!("invalid GitHub JSON payload: {err}"),
        })?;
        Ok((value, raw))
    }

    pub(crate) fn parse_json_list_with_raw<T: DeserializeOwned>(
        body: &[u8],
    ) -> Result<(Vec<T>, Vec<Value>), SourceError> {
        let raw_list: Vec<Value> = Self::parse_json(body)?;
        checklist_integration_core::transport::deserialize_json_list_with_raw(
            raw_list,
            "invalid GitHub JSON payload",
        )
    }

    pub(crate) fn resolve_attachment_target(
        &self,
        logical_url: &reqwest::Url,
    ) -> Result<(String, String, u16), SourceError> {
        let host = checklist_integration_core::transport::check_attachment_url_allowed(
            &self.manifest,
            logical_url.as_str(),
            logical_url.host_str(),
            None,
            logical_url.as_str(),
        )?;
        let port = logical_url.port_or_known_default().unwrap_or(443);
        let target = self.attachment_base_url.as_deref().map_or_else(
            || logical_url.to_string(),
            |base| {
                checklist_integration_core::transport::rewrite_override_url(
                    base,
                    Some(&host),
                    logical_url.path(),
                    logical_url.query(),
                )
            },
        );
        Ok((target, host, port))
    }
}

fn classify_api_response(
    ctx: &EdgeRequestContext,
    status: StatusCode,
    headers: HeaderMap,
    body: Vec<u8>,
    not_found: &NotFoundKind,
) -> Result<ApiResponse, SourceError> {
    if status == StatusCode::NOT_MODIFIED || status.is_success() {
        return Ok(ApiResponse {
            status,
            headers,
            body,
        });
    }
    if matches!(not_found, NotFoundKind::OptionalResource)
        && matches!(
            status,
            StatusCode::NOT_FOUND | StatusCode::GONE | StatusCode::UNPROCESSABLE_ENTITY
        )
    {
        return Ok(ApiResponse {
            status,
            headers,
            body,
        });
    }
    Err(errors::map_http_error(
        status,
        &headers,
        &body,
        ctx.observed_at,
        not_found,
    ))
}
