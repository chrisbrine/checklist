//! Bounded Gitea REST `/api/v1` HTTP transport, error mapping and pagination helpers.

mod direct;
pub(crate) mod outbound;
mod parse;

use std::sync::Arc;

use checklist_integration_core::{
    EdgeRequestContext, IntegrationProviderManifest, OutboundHttp, ResolvedCredential, SourceError,
};
use reqwest::header::HeaderMap;
use reqwest::{Client, Method, StatusCode, Url};
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::config::GiteaClientConfig;
use crate::manifest::GITEA_API_VERSION_PIN;

use parse::classify_status_error;
pub(crate) use parse::{build_query, compute_next_page, parse_url_host, read_header};

#[derive(Clone, Debug)]
pub(crate) enum MissingPolicy {
    Item(String),
    Scope(String),
    Optional,
}

pub(crate) struct GiteaRequest {
    pub(crate) method: Method,
    pub(crate) api_path: String,
    pub(crate) if_none_match: Option<String>,
    pub(crate) json_body: Option<Vec<u8>>,
    pub(crate) missing: MissingPolicy,
}

impl GiteaRequest {
    pub(crate) fn get(api_path: String, missing: MissingPolicy) -> Self {
        Self {
            method: Method::GET,
            api_path,
            if_none_match: None,
            json_body: None,
            missing,
        }
    }

    pub(crate) fn get_conditional(
        api_path: String,
        if_none_match: Option<String>,
        missing: MissingPolicy,
    ) -> Self {
        Self {
            method: Method::GET,
            api_path,
            if_none_match,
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
            if_none_match: None,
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

enum GiteaBackend {
    Direct(Client),
    Outbound(Arc<dyn OutboundHttp>),
}

pub(crate) struct GiteaTransport {
    backend: GiteaBackend,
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
            backend: GiteaBackend::Direct(client),
            config,
            manifest,
        }
    }

    pub(crate) fn with_outbound(
        config: GiteaClientConfig,
        outbound: Arc<dyn OutboundHttp>,
        manifest: IntegrationProviderManifest,
    ) -> Self {
        Self {
            backend: GiteaBackend::Outbound(outbound),
            config,
            manifest,
        }
    }

    pub(crate) fn build_client(config: &GiteaClientConfig) -> Result<Client, SourceError> {
        direct::build_http_client(config)
    }

    pub(crate) fn direct_client(&self) -> Option<&Client> {
        match &self.backend {
            GiteaBackend::Direct(client) => Some(client),
            GiteaBackend::Outbound(_) => None,
        }
    }

    pub(crate) fn outbound(&self) -> Option<&Arc<dyn OutboundHttp>> {
        match &self.backend {
            GiteaBackend::Outbound(outbound) => Some(outbound),
            GiteaBackend::Direct(_) => None,
        }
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
        logical_url: &Url,
        filename: &str,
    ) -> Result<(String, String, u16), SourceError> {
        let host = checklist_integration_core::transport::check_attachment_url_allowed(
            &self.manifest,
            logical_url.as_str(),
            logical_url.host_str(),
            Some(configured_host),
            filename,
        )?;
        let port = logical_url.port_or_known_default().unwrap_or(443);
        let wired = match &self.config.base_url_override {
            Some(origin) => checklist_integration_core::transport::rewrite_override_url(
                origin,
                None,
                logical_url.path(),
                logical_url.query(),
            ),
            None => logical_url.to_string(),
        };
        Ok((wired, host, port))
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
        let (status, headers, body) = match &self.backend {
            GiteaBackend::Direct(client) => {
                direct::send_direct(client, ctx, credential.secret(), &url, &req).await?
            }
            GiteaBackend::Outbound(outbound) => {
                outbound::send_outbound(outbound, ctx, &host, credential.secret(), url, &req)
                    .await?
            }
        };
        classify_response(ctx, status, headers, body, &req.missing)
    }

    pub(crate) fn decode_json<T: DeserializeOwned>(body: &[u8]) -> Result<T, SourceError> {
        serde_json::from_slice(body).map_err(|err| SourceError::ProviderUnreachable {
            status: None,
            message: format!("failed to parse Gitea JSON response: {err}"),
        })
    }

    pub(crate) fn decode_json_with_raw<T: DeserializeOwned>(
        body: &[u8],
    ) -> Result<(T, Value), SourceError> {
        let raw: Value = Self::decode_json(body)?;
        let parsed = T::deserialize(&raw).map_err(|err| SourceError::ProviderUnreachable {
            status: None,
            message: format!("failed to parse Gitea JSON response: {err}"),
        })?;
        Ok((parsed, raw))
    }

    /// Decode a Gitea JSON array endpoint, treating Go's serialized nil-slice `null` as empty.
    pub(crate) fn decode_json_list<T: DeserializeOwned>(
        body: &[u8],
    ) -> Result<Vec<T>, SourceError> {
        Ok(Self::decode_json::<Option<Vec<T>>>(body)?.unwrap_or_default())
    }

    pub(crate) fn decode_json_list_with_raw<T: DeserializeOwned>(
        body: &[u8],
    ) -> Result<(Vec<T>, Vec<Value>), SourceError> {
        let raw_list = Self::decode_json::<Option<Vec<Value>>>(body)?.unwrap_or_default();
        checklist_integration_core::transport::deserialize_json_list_with_raw(
            raw_list,
            "failed to parse Gitea JSON response",
        )
    }
}

fn classify_response(
    ctx: &EdgeRequestContext,
    status: StatusCode,
    headers: HeaderMap,
    body: Vec<u8>,
    missing: &MissingPolicy,
) -> Result<GiteaResponse, SourceError> {
    if status == StatusCode::NOT_MODIFIED || status.is_success() {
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
