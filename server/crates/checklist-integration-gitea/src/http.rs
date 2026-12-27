//! Bounded Gitea REST `/api/v1` HTTP transport, error mapping and pagination helpers.

mod parse;

use checklist_integration_core::{
    EdgeRequestContext, IntegrationProviderManifest, ResolvedCredential, SourceError,
};
use futures_util::StreamExt;
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderMap, USER_AGENT};
use reqwest::{Certificate, Client, Method, Response, StatusCode};
use serde::de::DeserializeOwned;

use crate::config::GiteaClientConfig;
use crate::manifest::GITEA_API_VERSION_PIN;

use parse::classify_status_error;
pub(crate) use parse::{build_query, compute_next_page, parse_url_host, read_header};

const AGENT_HEADER: &str = concat!("checklist-integration-gitea/", env!("CARGO_PKG_VERSION"));

#[derive(Clone, Debug)]
pub(crate) enum MissingPolicy {
    Item(String),
    Scope(String),
    Optional,
}

pub(crate) struct GiteaRequest {
    pub(crate) method: Method,
    pub(crate) api_path: String,
    pub(crate) json_body: Option<Vec<u8>>,
    pub(crate) missing: MissingPolicy,
}

impl GiteaRequest {
    pub(crate) fn get(api_path: String, missing: MissingPolicy) -> Self {
        Self {
            method: Method::GET,
            api_path,
            json_body: None,
            missing,
        }
    }

    pub(crate) fn json(
        method: Method,
        api_path: String,
        body: Vec<u8>,
        missing: MissingPolicy,
    ) -> Self {
        Self {
            method,
            api_path,
            json_body: Some(body),
            missing,
        }
    }
}

pub(crate) struct GiteaResponse {
    pub(crate) status: StatusCode,
    pub(crate) headers: HeaderMap,
    pub(crate) body: Vec<u8>,
}

pub(crate) struct GiteaTransport {
    client: Client,
    config: GiteaClientConfig,
    pub(crate) manifest: IntegrationProviderManifest,
}

impl GiteaTransport {
    pub(crate) fn new(
        config: GiteaClientConfig,
        client: Client,
        manifest: IntegrationProviderManifest,
    ) -> Self {
        Self {
            client,
            config,
            manifest,
        }
    }

    pub(crate) fn build_client(config: &GiteaClientConfig) -> Result<Client, SourceError> {
        build_http_client(config)
    }

    pub(crate) fn client(&self) -> &Client {
        &self.client
    }

    pub(crate) fn resolve_host(
        &self,
        ctx: &EdgeRequestContext,
        credential: &ResolvedCredential,
    ) -> Result<String, SourceError> {
        let chosen = if !ctx.host.trim().is_empty() {
            ctx.host.trim()
        } else {
            credential.host.trim()
        };
        let normalized = chosen.to_ascii_lowercase();
        if !self.manifest.host_allowed(&normalized, Some(&normalized)) {
            return Err(SourceError::InvalidInput {
                field: "host",
                message: format!("invalid Gitea host '{chosen}'"),
            });
        }
        Ok(normalized)
    }

    pub(crate) fn resolve_attachment_url(
        &self,
        configured_host: &str,
        logical_url: &str,
        filename: &str,
    ) -> Result<(String, String), SourceError> {
        let candidate_host = parse_url_host(logical_url).unwrap_or_default();
        if !self
            .manifest
            .url_allowed(logical_url, Some(configured_host))
        {
            return Err(SourceError::AttachmentHostDisallowed {
                filename: filename.to_owned(),
                host: candidate_host,
            });
        }
        let Some(override_origin) = &self.config.base_url_override else {
            return Ok((logical_url.to_owned(), candidate_host));
        };
        let rest = logical_url.strip_prefix("https://").unwrap_or_default();
        let path_query = rest.find(['/', '?', '#']).map_or("", |pos| &rest[pos..]);
        Ok((format!("{override_origin}{path_query}"), candidate_host))
    }

    pub(crate) async fn send(
        &self,
        ctx: &EdgeRequestContext,
        credential: &ResolvedCredential,
        req: GiteaRequest,
    ) -> Result<GiteaResponse, SourceError> {
        let host = self.resolve_host(ctx, credential)?;
        let origin = self
            .config
            .base_url_override
            .clone()
            .unwrap_or_else(|| format!("https://{host}"));
        let url = format!("{origin}{GITEA_API_VERSION_PIN}{}", req.api_path);
        let mut builder = self
            .client
            .request(req.method, &url)
            .header(ACCEPT, "application/json")
            .header(USER_AGENT, AGENT_HEADER)
            .header(AUTHORIZATION, format!("token {}", credential.secret()));
        if let Some(payload) = req.json_body {
            builder = builder
                .header(CONTENT_TYPE, "application/json")
                .body(payload);
        }
        let resp = builder
            .send()
            .await
            .map_err(|err| SourceError::ProviderUnreachable {
                status: None,
                message: format!("Gitea API request failed: {err}"),
            })?;
        self.collect_response(ctx, resp, &req.missing).await
    }

    async fn collect_response(
        &self,
        ctx: &EdgeRequestContext,
        resp: Response,
        missing: &MissingPolicy,
    ) -> Result<GiteaResponse, SourceError> {
        let status = resp.status();
        let headers = resp.headers().clone();
        let body = stream_capped_body(resp, ctx.max_response_bytes).await?;
        if status.is_success() {
            return Ok(GiteaResponse {
                status,
                headers,
                body,
            });
        }
        if matches!(missing, MissingPolicy::Optional)
            && matches!(
                status,
                StatusCode::NOT_FOUND
                    | StatusCode::GONE
                    | StatusCode::METHOD_NOT_ALLOWED
                    | StatusCode::NOT_IMPLEMENTED
            )
        {
            return Ok(GiteaResponse {
                status,
                headers,
                body,
            });
        }
        Err(classify_status_error(
            status,
            &headers,
            &body,
            ctx.observed_at,
            missing,
        ))
    }

    pub(crate) fn decode_json<T: DeserializeOwned>(body: &[u8]) -> Result<T, SourceError> {
        serde_json::from_slice(body).map_err(|err| SourceError::ProviderUnreachable {
            status: None,
            message: format!("failed to parse Gitea JSON response: {err}"),
        })
    }

    /// Decode a Gitea JSON array endpoint, treating Go's serialized nil-slice `null` as empty.
    pub(crate) fn decode_json_list<T: DeserializeOwned>(
        body: &[u8],
    ) -> Result<Vec<T>, SourceError> {
        Ok(Self::decode_json::<Option<Vec<T>>>(body)?.unwrap_or_default())
    }
}

fn build_http_client(config: &GiteaClientConfig) -> Result<Client, SourceError> {
    let mut builder = Client::builder()
        .no_proxy()
        .https_only(config.base_url_override.is_none())
        .connect_timeout(
            config
                .connect_timeout
                .max(std::time::Duration::from_secs(1)),
        )
        .timeout(
            config
                .request_timeout
                .max(std::time::Duration::from_secs(1)),
        )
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
