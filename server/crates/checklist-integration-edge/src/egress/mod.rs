//! Hardened outbound HTTPS client for `checklist-integration-edge` (§8.2).

mod ip_guard;
mod redirect;
mod resolver;
mod streaming;
mod transport;

#[cfg(test)]
mod adapter_isolation_tests;
#[cfg(test)]
pub(crate) mod test_fixtures;
#[cfg(test)]
mod tests;

#[cfg(test)]
use std::{collections::HashMap, net::SocketAddr};
use std::{sync::Arc, time::Duration, time::Instant};

use checklist_integration_core::{
    AttachmentSink, DEFAULT_MAX_RESPONSE_BYTES, DownloadedAttachment, IntegrationProviderManifest,
    SourceError,
};
use reqwest::{Client, Method, Url, header::HeaderMap};

use crate::{
    config::PinnedGiteaTarget, error::EgressError, logging::EdgeOperationLabel,
    rate_limit::RateLimitScheduler,
};

pub use ip_guard::{is_disallowed_ip, validate_resolved_ip, validate_target_url};
pub use redirect::MAX_REDIRECT_HOPS;
pub use resolver::{DnsLookup, DnsLookupFuture, SystemDnsLookup};
pub(crate) use streaming::read_bounded_bytes;

pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
pub const READ_TIMEOUT: Duration = Duration::from_secs(30);

/// Construction parameters for `EgressHttpClient` (dual CA roots and pinned Gitea target).
#[derive(Default)]
pub struct EgressConfig {
    pub public_ca_pem: Option<Vec<u8>>,
    pub fleet_ca_pem: Option<Vec<u8>>,
    pub pinned_gitea: Option<PinnedGiteaTarget>,
    pub dns_lookup: Option<Arc<dyn DnsLookup>>,
}

/// Outbound HTTP request submitted to `EgressHttpClient`.
#[derive(Clone)]
pub struct EgressRequest {
    pub method: Method,
    pub reject_redirects: bool,
    pub url: String,
    pub headers: HeaderMap,
    pub body: Option<Vec<u8>>,
    pub max_response_bytes: u64,
    pub configured_host: Option<String>,
    pub scope_key: Option<String>,
    pub correlation_id: String,
}

// A device grant can appear in a form body, and provider replies can contain tokens.
impl std::fmt::Debug for EgressRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EgressRequest")
            .field("method", &self.method)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for EgressResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EgressResponse")
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
}

impl EgressRequest {
    pub fn get(url: impl Into<String>, correlation_id: impl Into<String>) -> Self {
        Self {
            method: Method::GET,
            reject_redirects: false,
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

#[derive(Clone)]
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
    pub fn new(config: EgressConfig) -> Result<Self, EgressError> {
        Self::build(config, resolver::PublicSsrfResolver::new)
    }

    #[cfg(test)]
    pub(crate) fn new_with_test_dial_remap(
        config: EgressConfig,
        remap: Arc<HashMap<String, SocketAddr>>,
    ) -> Result<Self, EgressError> {
        Self::build(config, |dns| {
            resolver::PublicSsrfResolver::with_test_dial_remap(dns, remap)
        })
    }

    fn build(
        config: EgressConfig,
        make_pub: impl FnOnce(Arc<dyn DnsLookup>) -> resolver::PublicSsrfResolver,
    ) -> Result<Self, EgressError> {
        let dns = config
            .dns_lookup
            .unwrap_or_else(|| Arc::new(SystemDnsLookup));
        let public_client =
            transport::build_client(make_pub(Arc::clone(&dns)), config.public_ca_pem.as_deref())?;
        let fleet_ca = config.fleet_ca_pem.as_deref();
        let fleet_gitea_client = config
            .pinned_gitea
            .as_ref()
            .map(|p| {
                transport::build_client(
                    resolver::PinnedGiteaResolver::new(p.clone(), dns),
                    fleet_ca,
                )
            })
            .transpose()?;
        Ok(Self {
            public_client,
            fleet_gitea_client,
            pinned_gitea: config.pinned_gitea,
        })
    }

    /// Return a hardened, post-DNS SSRF-guarded `reqwest::Client` trusting ONLY `public_ca_pem`.
    pub fn public_adapter_client(&self) -> Client {
        self.public_client.clone()
    }

    /// Build a hardened `reqwest::Client` exclusively pinned to `pinned` (refusing all other hosts)
    /// and trusting ONLY `ca_pem` when provided (§8.2).
    pub fn build_pinned_gitea_client(
        pinned: &PinnedGiteaTarget,
        ca_pem: Option<&[u8]>,
    ) -> Result<Client, EgressError> {
        transport::build_client(resolver::StaticPinnedGiteaResolver(pinned.clone()), ca_pem)
    }

    pub async fn execute(
        &self,
        manifest: &IntegrationProviderManifest,
        req: EgressRequest,
        rl: &RateLimitScheduler,
    ) -> Result<EgressResponse, EgressError> {
        let started = Instant::now();
        let _permit = rl
            .acquire(&manifest.id, req.scope_key.as_deref())
            .await
            .map_err(|_| EgressError::TransportFailed)?;
        let cid = &req.correlation_id;
        let (resp, final_host, redirects_followed) =
            transport::run_redirect_chain(self, manifest, &req, rl)
                .await
                .inspect_err(|e| transport::log_egress_err(manifest, cid, started, e))?;
        let (status, headers) = (resp.status().as_u16(), resp.headers().clone());
        let body = streaming::read_bounded_body(resp, req.max_response_bytes)
            .await
            .inspect_err(|e| transport::log_egress_err(manifest, cid, started, e))?;
        transport::emit_egress_ok(
            EdgeOperationLabel::OutboundHttp,
            &manifest.id,
            (status, body.len() as u64),
            (started, cid),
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
        req: EgressRequest,
        filename: &str,
        sink: &mut dyn AttachmentSink,
        rl: &RateLimitScheduler,
    ) -> Result<DownloadedAttachment, SourceError> {
        let started = Instant::now();
        let _permit = rl
            .acquire(&manifest.id, req.scope_key.as_deref())
            .await
            .map_err(|_| SourceError::ProviderUnreachable {
                status: None,
                message: "egress concurrency limiter unavailable".to_owned(),
            })?;
        let host = Url::parse(&req.url)
            .ok()
            .and_then(|u| u.host_str().map(str::to_owned))
            .unwrap_or_else(|| "invalid".to_owned());
        let (resp, _, _) = transport::run_redirect_chain(self, manifest, &req, rl)
            .await
            .map_err(|err| {
                transport::log_egress_err(manifest, &req.correlation_id, started, &err);
                err.into_attachment_source_error(filename, &host)
            })?;
        let status = resp.status();
        transport::check_attachment_status(status, filename)?;
        let dl =
            streaming::stream_attachment_response(resp, filename, req.max_response_bytes, sink)
                .await?;
        transport::emit_egress_ok(
            EdgeOperationLabel::DownloadAttachment,
            &manifest.id,
            (status.as_u16(), dl.bytes_written),
            (started, &req.correlation_id),
        );
        Ok(dl)
    }

    pub(super) fn pinned_gitea(&self) -> Option<&PinnedGiteaTarget> {
        self.pinned_gitea.as_ref()
    }

    pub(super) fn select_client(&self, provider_id: &str, host: &str, port: u16) -> &Client {
        let pinned =
            ip_guard::is_pinned_gitea_target(provider_id, host, port, self.pinned_gitea.as_ref());
        if pinned && let Some(fleet) = &self.fleet_gitea_client {
            return fleet;
        }
        &self.public_client
    }
}
