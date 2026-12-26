//! Hardened outbound HTTPS client for `checklist-integration-edge` (§8.2).

mod ip_guard;
mod redirect;
mod resolver;
mod streaming;
mod transport;

#[cfg(test)]
mod test_fixtures;
#[cfg(test)]
mod tests;

#[cfg(test)]
use std::collections::HashMap;
#[cfg(test)]
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use checklist_integration_core::{
    AttachmentSink, DEFAULT_MAX_RESPONSE_BYTES, DownloadedAttachment, IntegrationProviderManifest,
    SourceError,
};
use reqwest::{Client, Method, Url, header::HeaderMap};

use crate::config::PinnedGiteaTarget;
use crate::error::EgressError;
use crate::logging::EdgeOperationLabel;
use crate::rate_limit::RateLimitScheduler;

pub use ip_guard::{is_disallowed_ip, validate_resolved_ip, validate_target_url};
pub use redirect::MAX_REDIRECT_HOPS;
pub use resolver::{DnsLookup, DnsLookupFuture, SystemDnsLookup};
pub(crate) use streaming::read_bounded_bytes;

/// Hard outbound TCP connect timeout (10 s, §8.2).
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Hard per-request read timeout (30 s, §8.2).
pub const READ_TIMEOUT: Duration = Duration::from_secs(30);

/// Construction parameters for `EgressHttpClient` including dual CA roots and pinned Gitea target.
#[derive(Default)]
pub struct EgressConfig {
    /// Explicit public root CA PEM bundle for public internet providers (overrides platform roots).
    pub public_ca_pem: Option<Vec<u8>>,
    /// Fleet private CA PEM bundle trusted ONLY for the pinned Fleet Gitea target.
    pub fleet_ca_pem: Option<Vec<u8>>,
    /// Optional operator-pinned Fleet Gitea target (sole private-IP exception for `gitea`).
    pub pinned_gitea: Option<PinnedGiteaTarget>,
    /// Optional custom DNS lookup (defaults to `SystemDnsLookup`).
    pub dns_lookup: Option<Arc<dyn DnsLookup>>,
}

/// Outbound HTTP request submitted to `EgressHttpClient`.
#[derive(Clone, Debug)]
pub struct EgressRequest {
    pub method: Method,
    pub url: String,
    pub headers: HeaderMap,
    pub body: Option<Vec<u8>>,
    pub max_response_bytes: u64,
    pub configured_host: Option<String>,
    pub scope_key: Option<String>,
    pub correlation_id: String,
}

impl EgressRequest {
    /// Construct a bounded HTTPS GET request with the default 8 MiB API JSON cap.
    pub fn get(url: impl Into<String>, correlation_id: impl Into<String>) -> Self {
        Self {
            method: Method::GET,
            url: url.into(),
            headers: HeaderMap::new(),
            body: None,
            max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
            configured_host: None,
            scope_key: None,
            correlation_id: correlation_id.into(),
        }
    }
}

/// Bounded HTTP response returned by `EgressHttpClient::execute`.
#[derive(Clone, Debug)]
pub struct EgressResponse {
    pub status: u16,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
    pub final_host: String,
    pub redirects_followed: usize,
}

/// Hardened egress HTTPS client used exclusively inside `checklist-integration-edge`.
pub struct EgressHttpClient {
    public_client: Client,
    fleet_gitea_client: Option<Client>,
    pinned_gitea: Option<PinnedGiteaTarget>,
}

impl EgressHttpClient {
    /// Build a hardened `EgressHttpClient` with dual CA trust split and post-DNS SSRF protection.
    pub fn new(config: EgressConfig) -> Result<Self, EgressError> {
        let dns: Arc<dyn DnsLookup> = config
            .dns_lookup
            .unwrap_or_else(|| Arc::new(SystemDnsLookup));
        Self::finish_build(
            resolver::PublicSsrfResolver::new(Arc::clone(&dns)),
            dns,
            (
                config.public_ca_pem.as_deref(),
                config.fleet_ca_pem.as_deref(),
            ),
            config.pinned_gitea,
        )
    }

    #[cfg(test)]
    pub(crate) fn new_with_test_dial_remap(
        config: EgressConfig,
        remap: Arc<HashMap<String, SocketAddr>>,
    ) -> Result<Self, EgressError> {
        let dns: Arc<dyn DnsLookup> = config
            .dns_lookup
            .unwrap_or_else(|| Arc::new(SystemDnsLookup));
        Self::finish_build(
            resolver::PublicSsrfResolver::with_test_dial_remap(Arc::clone(&dns), remap),
            dns,
            (
                config.public_ca_pem.as_deref(),
                config.fleet_ca_pem.as_deref(),
            ),
            config.pinned_gitea,
        )
    }

    fn finish_build(
        public_resolver: resolver::PublicSsrfResolver,
        dns: Arc<dyn DnsLookup>,
        ca_pems: (Option<&[u8]>, Option<&[u8]>),
        pinned_gitea: Option<PinnedGiteaTarget>,
    ) -> Result<Self, EgressError> {
        let public_client = transport::build_client(public_resolver, ca_pems.0)?;
        let fleet_gitea_client = match &pinned_gitea {
            Some(pinned) => Some(transport::build_client(
                resolver::PinnedGiteaResolver::new(pinned.clone(), dns),
                ca_pems.1,
            )?),
            None => None,
        };
        Ok(Self {
            public_client,
            fleet_gitea_client,
            pinned_gitea,
        })
    }

    pub async fn execute(
        &self,
        manifest: &IntegrationProviderManifest,
        request: EgressRequest,
        rate_limiter: &RateLimitScheduler,
    ) -> Result<EgressResponse, EgressError> {
        let started = Instant::now();
        let _permit = rate_limiter
            .acquire(&manifest.id, request.scope_key.as_deref())
            .await
            .map_err(|_| EgressError::TransportFailed)?;
        let cid = &request.correlation_id;
        let (response, final_host, redirects_followed) =
            transport::run_redirect_chain(self, manifest, &request, rate_limiter)
                .await
                .inspect_err(|e| transport::log_egress_err(manifest, cid, started, e))?;
        let status = response.status().as_u16();
        let headers = response.headers().clone();
        let body = streaming::read_bounded_body(response, request.max_response_bytes)
            .await
            .inspect_err(|e| transport::log_egress_err(manifest, cid, started, e))?;
        transport::emit_egress_ok(
            EdgeOperationLabel::OutboundHttp,
            &manifest.id,
            status,
            started,
            body.len() as u64,
            cid,
        );
        Ok(EgressResponse {
            status,
            headers,
            body,
            final_host,
            redirects_followed,
        })
    }

    /// Stream an allowlisted external attachment directly into `sink` (25 MiB hard cap).
    pub async fn stream_attachment(
        &self,
        manifest: &IntegrationProviderManifest,
        request: EgressRequest,
        filename: &str,
        sink: &mut dyn AttachmentSink,
        rate_limiter: &RateLimitScheduler,
    ) -> Result<DownloadedAttachment, SourceError> {
        let started = Instant::now();
        let _permit = rate_limiter
            .acquire(&manifest.id, request.scope_key.as_deref())
            .await
            .map_err(|_| SourceError::ProviderUnreachable {
                status: None,
                message: "egress concurrency limiter unavailable".to_owned(),
            })?;
        let host_for_err = Url::parse(&request.url)
            .ok()
            .and_then(|u| u.host_str().map(str::to_owned))
            .unwrap_or_else(|| "invalid".to_owned());
        let (response, _, _) =
            transport::run_redirect_chain(self, manifest, &request, rate_limiter)
                .await
                .map_err(|err| {
                    transport::log_egress_err(manifest, &request.correlation_id, started, &err);
                    err.into_attachment_source_error(filename, &host_for_err)
                })?;
        let status = response.status();
        transport::check_attachment_status(status, filename)?;
        let downloaded = streaming::stream_attachment_response(
            response,
            filename,
            request.max_response_bytes,
            sink,
        )
        .await?;
        transport::emit_egress_ok(
            EdgeOperationLabel::DownloadAttachment,
            &manifest.id,
            status.as_u16(),
            started,
            downloaded.bytes_written,
            &request.correlation_id,
        );
        Ok(downloaded)
    }

    pub(super) fn pinned_gitea(&self) -> Option<&PinnedGiteaTarget> {
        self.pinned_gitea.as_ref()
    }

    pub(super) fn select_client(&self, provider_id: &str, host: &str, port: u16) -> &Client {
        if ip_guard::is_pinned_gitea_target(provider_id, host, port, self.pinned_gitea.as_ref())
            && let Some(fleet) = &self.fleet_gitea_client
        {
            return fleet;
        }
        &self.public_client
    }
}
