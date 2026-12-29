//! Direct `reqwest::Client` execution helpers for standalone `GiteaTransport`.

use checklist_integration_core::{EdgeRequestContext, SourceError};
use futures_util::StreamExt;
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderMap, USER_AGENT};
use reqwest::{Certificate, Client, Response, StatusCode};

use crate::config::GiteaClientConfig;
use crate::http::GiteaRequest;

const AGENT_HEADER: &str = concat!("checklist-integration-gitea/", env!("CARGO_PKG_VERSION"));

pub(super) async fn send_direct(
    client: &Client,
    ctx: &EdgeRequestContext,
    token: &str,
    url: &str,
    req: &GiteaRequest,
) -> Result<(StatusCode, HeaderMap, Vec<u8>), SourceError> {
    let mut builder = client
        .request(req.method.clone(), url)
        .header(ACCEPT, "application/json")
        .header(USER_AGENT, AGENT_HEADER)
        .header(AUTHORIZATION, format!("token {token}"));
    if let Some(etag) = &req.if_none_match {
        builder = builder.header("If-None-Match", etag);
    }
    if let Some(payload) = &req.json_body {
        builder = builder
            .header(CONTENT_TYPE, "application/json")
            .body(payload.clone());
    }
    let resp = builder
        .send()
        .await
        .map_err(|err| SourceError::ProviderUnreachable {
            status: None,
            message: format!("Gitea API request failed: {err}"),
        })?;
    let (status, headers) = (resp.status(), resp.headers().clone());
    if status == StatusCode::NOT_MODIFIED {
        return Ok((status, headers, Vec::new()));
    }
    let body = stream_capped_body(resp, ctx.max_response_bytes).await?;
    Ok((status, headers, body))
}

pub(super) fn build_http_client(config: &GiteaClientConfig) -> Result<Client, SourceError> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let req_timeout = config
        .request_timeout
        .max(std::time::Duration::from_secs(1));
    let mut builder = Client::builder()
        .no_proxy()
        .https_only(config.base_url_override.is_none())
        .connect_timeout(
            config
                .connect_timeout
                .max(std::time::Duration::from_secs(1)),
        )
        .read_timeout(req_timeout)
        .timeout(req_timeout)
        .redirect(reqwest::redirect::Policy::none());
    if let Some(pem) = &config.fleet_ca_pem {
        let certs = Certificate::from_pem_bundle(pem).map_err(|err| SourceError::InvalidInput {
            field: "fleet_ca_pem",
            message: format!("invalid Fleet CA PEM bundle: {err}"),
        })?;
        if certs.is_empty() {
            return Err(SourceError::InvalidInput {
                field: "fleet_ca_pem",
                message: "Fleet CA PEM bundle contains no certificates".to_owned(),
            });
        }
        builder = builder.tls_certs_only(certs);
    }
    builder
        .build()
        .map_err(|err| SourceError::ProviderUnreachable {
            status: None,
            message: format!("could not initialize Gitea HTTP client: {err}"),
        })
}

async fn stream_capped_body(resp: Response, limit: u64) -> Result<Vec<u8>, SourceError> {
    let status_num = resp.status().as_u16();
    if let Some(declared) = resp.content_length()
        && declared > limit
    {
        return Err(SourceError::ProviderUnreachable {
            status: Some(status_num),
            message: format!("Gitea response length {declared} exceeds {limit} bytes"),
        });
    }
    let mut chunks = resp.bytes_stream();
    let mut buf = Vec::new();
    while let Some(next) = chunks.next().await {
        let piece = next.map_err(|err| SourceError::ProviderUnreachable {
            status: Some(status_num),
            message: format!("Gitea response stream interrupted: {err}"),
        })?;
        let total = (buf.len() as u64).saturating_add(piece.len() as u64);
        if total > limit {
            return Err(SourceError::ProviderUnreachable {
                status: Some(status_num),
                message: format!("Gitea response stream exceeded {limit} bytes"),
            });
        }
        buf.extend_from_slice(&piece);
    }
    Ok(buf)
}
