//! Bounded HTTP transport for Sentry API v0 JSON requests (§8.2).

pub(crate) mod download;
pub(crate) mod errors;
pub(crate) mod headers;
mod outbound;

use std::sync::Arc;

use checklist_integration_core as core;
use core::{
    AttachmentSink, DownloadedAttachment, EdgeRequestContext, ExternalAttachmentRef,
    IntegrationProviderManifest, OutboundHttp, ResolvedCredential, SourceError,
};
use reqwest::header::HeaderMap;
use reqwest::{Client, Method};
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::config::SentryConfig;
pub(in crate::http) use outbound::read_bounded_bytes;

pub(crate) struct TypedResponse<T> {
    pub(crate) value: T,
    pub(crate) headers: HeaderMap,
}

pub(crate) struct JsonResponse<T> {
    pub(crate) value: T,
    pub(crate) raw: Value,
}

pub(crate) struct ApiCall<'a> {
    pub(crate) method: Method,
    pub(crate) logical_host: &'a str,
    pub(crate) path_and_query: &'a str,
    pub(crate) body: Option<&'a Value>,
    pub(crate) err_ctx: errors::ErrorContext<'a>,
}

enum SentryTransport {
    Direct(Client),
    Outbound(Arc<dyn OutboundHttp>),
}

pub(crate) struct SentryHttp {
    transport: SentryTransport,
    config: SentryConfig,
    pub(super) manifest: IntegrationProviderManifest,
}

impl SentryHttp {
    pub(crate) fn new(
        config: SentryConfig,
        manifest: IntegrationProviderManifest,
    ) -> Result<Self, SourceError> {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let min_timeout = std::time::Duration::from_secs(1);
        let req_timeout = config.request_timeout.max(min_timeout);
        let mut builder = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(config.connect_timeout.max(min_timeout))
            .read_timeout(req_timeout)
            .timeout(req_timeout);
        if config.api_base_url.is_none() && config.regional_base_urls.is_empty() {
            builder = builder.https_only(true);
        }
        if let Some(pem) = &config.public_ca_pem {
            builder = builder.tls_certs_only(outbound::parse_sentry_ca_pem(pem)?);
        }
        let client = builder
            .build()
            .map_err(|err| SourceError::ProviderUnreachable {
                status: None,
                message: format!("failed to build Sentry HTTP client: {err}"),
            })?;
        Ok(Self {
            transport: SentryTransport::Direct(client),
            config,
            manifest,
        })
    }

    pub(crate) fn with_outbound(
        config: SentryConfig,
        outbound: Arc<dyn OutboundHttp>,
        manifest: IntegrationProviderManifest,
    ) -> Self {
        Self {
            transport: SentryTransport::Outbound(outbound),
            config,
            manifest,
        }
    }

    pub(super) fn direct_client(&self) -> Option<&Client> {
        match &self.transport {
            SentryTransport::Direct(client) => Some(client),
            SentryTransport::Outbound(_) => None,
        }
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
        headers::extract_url_host(url).ok_or_else(|| SourceError::InvalidInput {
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
    ) -> Result<TypedResponse<T>, SourceError> {
        let call = ApiCall {
            method: Method::GET,
            logical_host,
            path_and_query,
            body: None,
            err_ctx,
        };
        self.call_json(ctx, credential, call).await
    }

    pub(crate) async fn get_json_with_raw<T: DeserializeOwned>(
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
        let (bytes, _) = self.execute_call(ctx, credential, call).await?;
        parse_json_with_raw(&bytes)
    }

    pub(crate) async fn call_json<T: DeserializeOwned>(
        &self,
        ctx: &EdgeRequestContext,
        credential: &ResolvedCredential,
        call: ApiCall<'_>,
    ) -> Result<TypedResponse<T>, SourceError> {
        let (bytes, headers) = self.execute_call(ctx, credential, call).await?;
        let value =
            serde_json::from_slice(&bytes).map_err(|err| classify_parse_error(&bytes, &err))?;
        Ok(TypedResponse { value, headers })
    }

    async fn execute_call(
        &self,
        ctx: &EdgeRequestContext,
        credential: &ResolvedCredential,
        call: ApiCall<'_>,
    ) -> Result<(Vec<u8>, HeaderMap), SourceError> {
        let origin = self.resolve_origin(call.logical_host)?;
        let url = format!("{origin}{}", call.path_and_query);
        let body = call
            .body
            .map(|payload| {
                serde_json::to_vec(payload).map_err(|err| SourceError::InvalidInput {
                    field: "request_body",
                    message: format!("failed to serialize Sentry JSON body: {err}"),
                })
            })
            .transpose()?;
        let (status, headers, bytes) = match &self.transport {
            SentryTransport::Direct(client) => {
                outbound::send_direct(client, ctx, credential, (call.method, &url, body)).await?
            }
            SentryTransport::Outbound(outbound) => {
                outbound::send_outbound(outbound, ctx, credential, (call.method, url, body)).await?
            }
        };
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
        Ok((bytes, headers))
    }

    pub(crate) async fn stream_attachment(
        &self,
        ctx: &EdgeRequestContext,
        credential: &ResolvedCredential,
        attachment: &ExternalAttachmentRef,
        max_bytes: u64,
        sink: &mut dyn AttachmentSink,
    ) -> Result<DownloadedAttachment, SourceError> {
        if let SentryTransport::Outbound(outbound) = &self.transport {
            return outbound::stream_attachment_outbound(
                &self.manifest,
                outbound,
                ctx,
                credential,
                (attachment, max_bytes),
                sink,
            )
            .await;
        }
        download::stream_attachment(self, ctx, credential, attachment, max_bytes, sink).await
    }
}

fn parse_json_with_raw<T: DeserializeOwned>(bytes: &[u8]) -> Result<JsonResponse<T>, SourceError> {
    let raw: Value =
        serde_json::from_slice(bytes).map_err(|err| SourceError::ProviderUnreachable {
            status: None,
            message: format!("invalid JSON from Sentry: {err}"),
        })?;
    let value = T::deserialize(&raw).map_err(|err| SourceError::ProviderUnreachable {
        status: None,
        message: format!("unexpected Sentry JSON shape: {err}"),
    })?;
    Ok(JsonResponse { value, raw })
}

fn classify_parse_error(bytes: &[u8], err: &serde_json::Error) -> SourceError {
    let prefix = if serde_json::from_slice::<serde::de::IgnoredAny>(bytes).is_ok() {
        "unexpected Sentry JSON shape"
    } else {
        "invalid JSON from Sentry"
    };
    SourceError::ProviderUnreachable {
        status: None,
        message: format!("{prefix}: {err}"),
    }
}
