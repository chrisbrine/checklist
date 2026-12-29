//! Direct `reqwest::Client` execution helpers for standalone `GitHubHttpClient`.

use std::time::Duration as StdDuration;

use checklist_integration_core::{EdgeRequestContext, SourceError};
use futures_util::StreamExt;
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderMap, USER_AGENT};
use reqwest::{Client, Response, StatusCode};

use crate::http::ApiRequest;
use crate::manifest::GITHUB_API_VERSION;
use crate::source::GitHubClientConfig;

const USER_AGENT_VALUE: &str = concat!("checklist-integration-github/", env!("CARGO_PKG_VERSION"));
const ACCEPT_GITHUB_JSON: &str = "application/vnd.github+json";
const API_VERSION_HEADER: &str = "X-GitHub-Api-Version";

pub(super) fn build_direct_client(config: &GitHubClientConfig) -> Result<Client, SourceError> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let req_timeout = StdDuration::from_secs(config.request_timeout_secs.max(1));
    let mut builder = Client::builder()
        .no_proxy()
        .https_only(config.api_base_url.starts_with("https://"))
        .connect_timeout(StdDuration::from_secs(config.connect_timeout_secs.max(1)))
        .read_timeout(req_timeout)
        .timeout(req_timeout)
        .redirect(reqwest::redirect::Policy::none());
    if let Some(pem) = &config.public_ca_pem {
        builder = builder.tls_certs_only(parse_github_ca_pem(pem)?);
    }
    builder
        .build()
        .map_err(|err| SourceError::ProviderUnreachable {
            status: None,
            message: format!("failed to build GitHub HTTP client: {err}"),
        })
}

pub(super) async fn send_direct_api(
    client: &Client,
    ctx: &EdgeRequestContext,
    url: &str,
    req: &ApiRequest<'_>,
) -> Result<(StatusCode, HeaderMap, Vec<u8>), SourceError> {
    let mut builder = client
        .request(req.method.clone(), url)
        .header(ACCEPT, ACCEPT_GITHUB_JSON)
        .header(API_VERSION_HEADER, GITHUB_API_VERSION)
        .header(USER_AGENT, USER_AGENT_VALUE);
    if let Some(token) = req.bearer_token {
        builder = builder.header(AUTHORIZATION, format!("Bearer {token}"));
    }
    if let Some(etag) = req.if_none_match {
        builder = builder.header("If-None-Match", etag);
    }
    if let Some(body) = &req.json_body {
        builder = builder
            .header(CONTENT_TYPE, "application/json")
            .body(body.clone());
    }
    let response = builder
        .send()
        .await
        .map_err(|err| SourceError::ProviderUnreachable {
            status: None,
            message: format!("GitHub request failed: {err}"),
        })?;
    let (status, headers) = (response.status(), response.headers().clone());
    if status == StatusCode::NOT_MODIFIED {
        return Ok((status, headers, Vec::new()));
    }
    let body = read_bounded_bytes(response, ctx.max_response_bytes).await?;
    Ok((status, headers, body))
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
