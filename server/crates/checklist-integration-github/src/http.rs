//! Bounded HTTP client wrapper and GitHub REST request execution.

mod errors;

use std::time::Duration as StdDuration;

use checklist_integration_core::{EdgeRequestContext, IntegrationProviderManifest, SourceError};
use futures_util::StreamExt;
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderMap, USER_AGENT};
use reqwest::{Client, Method, Response, StatusCode};
use serde::de::DeserializeOwned;

use crate::manifest::GITHUB_API_VERSION;
use crate::source::GitHubClientConfig;

pub(crate) use errors::{
    encode_query_string, extract_https_host, header_str, parse_github_expiration_header,
    parse_link_next_page,
};

const USER_AGENT_VALUE: &str = concat!("checklist-integration-github/", env!("CARGO_PKG_VERSION"));
const ACCEPT_GITHUB_JSON: &str = "application/vnd.github+json";
const API_VERSION_HEADER: &str = "X-GitHub-Api-Version";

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

pub(crate) struct GitHubHttpClient {
    pub(crate) client: Client,
    pub(crate) api_base_url: String,
    pub(crate) attachment_base_url: Option<String>,
    pub(crate) manifest: IntegrationProviderManifest,
}

impl GitHubHttpClient {
    pub(crate) fn new(
        config: GitHubClientConfig,
        manifest: IntegrationProviderManifest,
    ) -> Result<Self, SourceError> {
        let mut builder = Client::builder()
            .no_proxy()
            .https_only(config.api_base_url.starts_with("https://"))
            .connect_timeout(StdDuration::from_secs(config.connect_timeout_secs.max(1)))
            .timeout(StdDuration::from_secs(config.request_timeout_secs.max(1)))
            .redirect(reqwest::redirect::Policy::none());
        if let Some(pem) = &config.public_ca_pem {
            builder = builder.tls_certs_only(parse_github_ca_pem(pem)?);
        }
        let client = builder
            .build()
            .map_err(|err| SourceError::ProviderUnreachable {
                status: None,
                message: format!("failed to build GitHub HTTP client: {err}"),
            })?;
        Ok(Self::with_client(config, client, manifest))
    }

    pub(crate) fn with_client(
        config: GitHubClientConfig,
        client: Client,
        manifest: IntegrationProviderManifest,
    ) -> Self {
        Self {
            client,
            api_base_url: config.api_base_url.trim_end_matches('/').to_owned(),
            attachment_base_url: config
                .attachment_base_url
                .map(|url| url.trim_end_matches('/').to_owned()),
            manifest,
        }
    }

    pub(crate) async fn send_api(
        &self,
        ctx: &EdgeRequestContext,
        req: ApiRequest<'_>,
    ) -> Result<ApiResponse, SourceError> {
        let url = format!("{}{}", self.api_base_url, req.path_and_query);
        let mut builder = self
            .client
            .request(req.method, &url)
            .header(ACCEPT, ACCEPT_GITHUB_JSON)
            .header(API_VERSION_HEADER, GITHUB_API_VERSION)
            .header(USER_AGENT, USER_AGENT_VALUE);
        if let Some(token) = req.bearer_token {
            builder = builder.header(AUTHORIZATION, format!("Bearer {token}"));
        }
        if let Some(etag) = req.if_none_match {
            builder = builder.header("If-None-Match", etag);
        }
        if let Some(body) = req.json_body {
            builder = builder.header(CONTENT_TYPE, "application/json").body(body);
        }
        let response = builder
            .send()
            .await
            .map_err(|err| SourceError::ProviderUnreachable {
                status: None,
                message: format!("GitHub request failed: {err}"),
            })?;
        self.finish_api_response(ctx, response, &req.not_found)
            .await
    }

    async fn finish_api_response(
        &self,
        ctx: &EdgeRequestContext,
        response: Response,
        not_found: &NotFoundKind,
    ) -> Result<ApiResponse, SourceError> {
        let status = response.status();
        let headers = response.headers().clone();
        if status == StatusCode::NOT_MODIFIED {
            return Ok(ApiResponse {
                status,
                headers,
                body: Vec::new(),
            });
        }
        let body = read_bounded_bytes(response, ctx.max_response_bytes).await?;
        if status.is_success() {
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

    pub(crate) fn parse_json<T: DeserializeOwned>(body: &[u8]) -> Result<T, SourceError> {
        serde_json::from_slice(body).map_err(|err| SourceError::ProviderUnreachable {
            status: None,
            message: format!("invalid GitHub JSON payload: {err}"),
        })
    }

    pub(crate) fn resolve_attachment_target(
        &self,
        logical_url: &str,
    ) -> Result<(String, String), SourceError> {
        let host = extract_https_host(logical_url).unwrap_or_default();
        if !self.manifest.url_allowed(logical_url, None) {
            return Err(SourceError::AttachmentHostDisallowed {
                filename: logical_url.to_owned(),
                host,
            });
        }
        let Some(override_base) = &self.attachment_base_url else {
            return Ok((logical_url.to_owned(), host));
        };
        let rest = logical_url.strip_prefix("https://").unwrap_or_default();
        let path_part = rest.find(['/', '?', '#']).map_or("", |idx| &rest[idx..]);
        Ok((format!("{override_base}/{host}{path_part}"), host))
    }
}

fn parse_github_ca_pem(pem: &[u8]) -> Result<Vec<reqwest::Certificate>, SourceError> {
    let certs =
        reqwest::Certificate::from_pem_bundle(pem).map_err(|err| SourceError::InvalidInput {
            field: "public_ca_pem",
            message: format!("invalid GitHub public CA bundle: {err}"),
        })?;
    if certs.is_empty() {
        return Err(SourceError::InvalidInput {
            field: "public_ca_pem",
            message: "GitHub public CA bundle has no certificates".to_owned(),
        });
    }
    Ok(certs)
}

async fn read_bounded_bytes(response: Response, max_bytes: u64) -> Result<Vec<u8>, SourceError> {
    if let Some(len) = response.content_length()
        && len > max_bytes
    {
        return Err(SourceError::ProviderUnreachable {
            status: Some(response.status().as_u16()),
            message: format!("GitHub response {len} bytes exceeds {max_bytes} byte cap"),
        });
    }
    let mut stream = response.bytes_stream();
    let mut out = Vec::new();
    while let Some(chunk_res) = stream.next().await {
        let chunk = chunk_res.map_err(|err| SourceError::ProviderUnreachable {
            status: None,
            message: format!("failed reading GitHub response stream: {err}"),
        })?;
        let next_len = (out.len() as u64).saturating_add(chunk.len() as u64);
        if next_len > max_bytes {
            return Err(SourceError::ProviderUnreachable {
                status: None,
                message: format!("GitHub response exceeded {max_bytes} byte cap"),
            });
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}
