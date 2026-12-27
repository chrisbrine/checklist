//! Bounded HTTP transport for Sentry API v0 JSON requests (§8.2).

pub(crate) mod download;
pub(crate) mod errors;
pub(crate) mod headers;

use checklist_integration_core as core;
use core::{AttachmentSink, DownloadedAttachment, EdgeRequestContext, ExternalAttachmentRef};
use core::{IntegrationProviderManifest, ResolvedCredential, SourceError};
use futures_util::StreamExt;
use reqwest::header::{self, HeaderMap};
use reqwest::{Client, Method, Response, StatusCode};
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::config::SentryConfig;
use crate::manifest::SENTRY_ADAPTER_VERSION;

pub(crate) struct JsonResponse<T> {
    pub(crate) value: T,
    pub(crate) raw: Value,
    pub(crate) headers: HeaderMap,
}

pub(crate) struct ApiCall<'a> {
    pub(crate) method: Method,
    pub(crate) logical_host: &'a str,
    pub(crate) path_and_query: &'a str,
    pub(crate) body: Option<&'a Value>,
    pub(crate) err_ctx: errors::ErrorContext<'a>,
}

pub(crate) struct SentryHttp {
    pub(super) client: Client,
    config: SentryConfig,
    pub(super) manifest: IntegrationProviderManifest,
}

impl SentryHttp {
    pub(crate) fn new(config: SentryConfig, manifest: IntegrationProviderManifest) -> Self {
        Self::try_new(config.clone(), manifest.clone()).unwrap_or_else(|_| Self {
            client: Client::new(),
            config,
            manifest,
        })
    }

    pub(crate) fn with_client(
        config: SentryConfig,
        client: Client,
        manifest: IntegrationProviderManifest,
    ) -> Self {
        Self {
            client,
            config,
            manifest,
        }
    }

    pub(crate) fn try_new(
        config: SentryConfig,
        manifest: IntegrationProviderManifest,
    ) -> Result<Self, SourceError> {
        let min_timeout = std::time::Duration::from_secs(1);
        let mut builder = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(config.connect_timeout.max(min_timeout))
            .timeout(config.request_timeout.max(min_timeout));
        if config.api_base_url.is_none() && config.regional_base_urls.is_empty() {
            builder = builder.https_only(true);
        }
        if let Some(pem) = &config.public_ca_pem {
            builder = builder.tls_certs_only(parse_sentry_ca_pem(pem)?);
        }
        let client = builder
            .build()
            .map_err(|err| SourceError::ProviderUnreachable {
                status: None,
                message: format!("failed to build Sentry HTTP client: {err}"),
            })?;
        Ok(Self {
            client,
            config,
            manifest,
        })
    }

    pub(crate) fn validate_host(&self, host: &str) -> Result<String, SourceError> {
        let normalized = host.trim().to_ascii_lowercase();
        if self.manifest.host_allowed(&normalized, None) {
            Ok(normalized)
        } else {
            Err(SourceError::InvalidInput {
                field: "host",
                message: format!("host '{host}' is not in Sentry allowlist"),
            })
        }
    }

    pub(crate) fn extract_validated_region_host(&self, url: &str) -> Result<String, SourceError> {
        if !self.manifest.url_allowed(url, None) {
            return Err(SourceError::InvalidInput {
                field: "region_url",
                message: format!("regional API URL '{url}' is not an allowlisted Sentry HTTPS URL"),
            });
        }
        headers::extract_url_host(url)
            .map(str::to_ascii_lowercase)
            .ok_or_else(|| SourceError::InvalidInput {
                field: "region_url",
                message: format!("unable to parse host from regional API URL '{url}'"),
            })
    }

    pub(crate) fn resolve_origin(&self, logical_host: &str) -> Result<String, SourceError> {
        let host = self.validate_host(logical_host)?;
        if let Some(override_url) = self.config.regional_base_urls.get(&host) {
            return Ok(override_url.trim_end_matches('/').to_owned());
        }
        if let Some(base_url) = &self.config.api_base_url {
            return Ok(base_url.trim_end_matches('/').to_owned());
        }
        Ok(format!("https://{host}"))
    }

    pub(crate) async fn get_json<T: DeserializeOwned>(
        &self,
        ctx: &EdgeRequestContext,
        credential: &ResolvedCredential,
        logical_host: &str,
        path_and_query: &str,
        err_ctx: errors::ErrorContext<'_>,
    ) -> Result<JsonResponse<T>, SourceError> {
        let call = ApiCall {
            method: Method::GET,
            logical_host,
            path_and_query,
            body: None,
            err_ctx,
        };
        self.call_json(ctx, credential, call).await
    }

    pub(crate) async fn call_json<T: DeserializeOwned>(
        &self,
        ctx: &EdgeRequestContext,
        credential: &ResolvedCredential,
        call: ApiCall<'_>,
    ) -> Result<JsonResponse<T>, SourceError> {
        let origin = self.resolve_origin(call.logical_host)?;
        let url = format!("{origin}{}", call.path_and_query);
        let mut req = self
            .client
            .request(call.method, &url)
            .header(
                header::AUTHORIZATION,
                format!("Bearer {}", credential.secret()),
            )
            .header(header::ACCEPT, "application/json")
            .header(
                header::USER_AGENT,
                format!("checklist-integration-sentry/{SENTRY_ADAPTER_VERSION}"),
            );
        if let Some(payload) = call.body {
            let bytes = serde_json::to_vec(payload).map_err(|err| SourceError::InvalidInput {
                field: "request_body",
                message: format!("failed to serialize Sentry JSON body: {err}"),
            })?;
            req = req
                .header(header::CONTENT_TYPE, "application/json")
                .body(bytes);
        }
        let resp = req
            .send()
            .await
            .map_err(|err| SourceError::ProviderUnreachable {
                status: err.status().map(|s| s.as_u16()),
                message: format!("Sentry request failed: {err}"),
            })?;
        let status = resp.status();
        let headers = resp.headers().clone();
        let bytes = read_bounded_bytes(resp, ctx.max_response_bytes).await?;
        if !status.is_success() {
            return Err(errors::map_http_error(
                status,
                &headers,
                &bytes,
                ctx.observed_at,
                credential.expires_at,
                call.err_ctx,
            ));
        }
        parse_json_response(&bytes, headers)
    }

    pub(crate) async fn stream_attachment(
        &self,
        ctx: &EdgeRequestContext,
        credential: &ResolvedCredential,
        attachment: &ExternalAttachmentRef,
        max_bytes: u64,
        sink: &mut dyn AttachmentSink,
    ) -> Result<DownloadedAttachment, SourceError> {
        download::stream_attachment(self, ctx, credential, attachment, max_bytes, sink).await
    }
}

fn parse_sentry_ca_pem(pem: &[u8]) -> Result<Vec<reqwest::Certificate>, SourceError> {
    let certs =
        reqwest::Certificate::from_pem_bundle(pem).map_err(|err| SourceError::InvalidInput {
            field: "public_ca_pem",
            message: format!("invalid Sentry public CA bundle: {err}"),
        })?;
    if certs.is_empty() {
        return Err(SourceError::InvalidInput {
            field: "public_ca_pem",
            message: "Sentry public CA bundle has no certificates".to_owned(),
        });
    }
    Ok(certs)
}

pub(super) async fn read_bounded_bytes(
    resp: Response,
    max_bytes: u64,
) -> Result<Vec<u8>, SourceError> {
    let cap = max_bytes.max(1);
    let mut stream = resp.bytes_stream();
    let mut buf = Vec::new();
    while let Some(chunk_res) = stream.next().await {
        let chunk = chunk_res.map_err(|err| SourceError::ProviderUnreachable {
            status: None,
            message: format!("failed to read Sentry response body: {err}"),
        })?;
        let next_len = (buf.len() as u64).saturating_add(chunk.len() as u64);
        if next_len > cap {
            return Err(SourceError::ProviderUnreachable {
                status: Some(StatusCode::PAYLOAD_TOO_LARGE.as_u16()),
                message: format!("Sentry response exceeded {cap} byte cap"),
            });
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

fn parse_json_response<T: DeserializeOwned>(
    bytes: &[u8],
    headers: HeaderMap,
) -> Result<JsonResponse<T>, SourceError> {
    let raw: Value =
        serde_json::from_slice(bytes).map_err(|err| SourceError::ProviderUnreachable {
            status: None,
            message: format!("invalid JSON from Sentry: {err}"),
        })?;
    let value: T =
        serde_json::from_value(raw.clone()).map_err(|err| SourceError::ProviderUnreachable {
            status: None,
            message: format!("unexpected Sentry JSON shape: {err}"),
        })?;
    Ok(JsonResponse {
        value,
        raw,
        headers,
    })
}
