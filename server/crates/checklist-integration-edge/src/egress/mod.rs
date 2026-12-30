//! Hardened outbound HTTPS client for `checklist-integration-edge` (§8.2).
#[cfg(test)]
mod adapter_isolation_tests;
mod executor;
mod ip_guard;
mod redirect;
mod resolver;
mod streaming;
#[cfg(test)]
pub(crate) mod test_fixtures;
#[cfg(test)]
mod tests;
mod transport;

#[cfg(test)]
use std::{collections::HashMap, net::SocketAddr};
use std::{sync::Arc, time::Duration, time::Instant};

use checklist_integration_core::{
    AttachmentSink, DEFAULT_MAX_RESPONSE_BYTES, DownloadedAttachment, IntegrationProviderManifest,
    SourceError,
};
use reqwest::{Client, Method, Url, header::HeaderMap};
use zeroize::Zeroize;

use crate::{
    config::PinnedGiteaTarget,
    error::{EdgeError, EgressError},
    logging::EdgeOperationLabel,
    metrics::EdgeMetrics,
    rate_limit::RateLimitScheduler,
};
use tracing::Instrument as _;

pub(crate) use executor::EdgeEgressExecutor;
pub use ip_guard::{is_disallowed_ip, validate_resolved_ip, validate_target_url};
pub use redirect::MAX_REDIRECT_HOPS;
pub use resolver::{DnsLookup, DnsLookupFuture, SystemDnsLookup};
pub(crate) use streaming::read_bounded_bytes;

pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
pub const READ_TIMEOUT: Duration = Duration::from_secs(30);
pub(crate) const REQUEST_TIMEOUT: Duration = Duration::from_secs(45);
pub(crate) const ATTACHMENT_TIMEOUT: Duration = Duration::from_secs(55);

#[derive(Default)]
pub struct EgressConfig {
    pub public_ca_pem: Option<Vec<u8>>,
    pub fleet_ca_pem: Option<Vec<u8>>,
    pub pinned_gitea: Option<PinnedGiteaTarget>,
    pub dns_lookup: Option<Arc<dyn DnsLookup>>,
}
#[derive(Clone)]
pub struct EgressRequest {
    pub method: Method,
    pub reject_redirects: bool,
    pub pass_through_redirects: bool,
    pub url: String,
    pub headers: HeaderMap,
    pub body: Option<Vec<u8>>,
    pub max_response_bytes: u64,
    pub configured_host: Option<String>,
    pub scope_key: Option<String>,
    pub correlation_id: String,
}
impl Drop for EgressRequest {
    fn drop(&mut self) {
        if let Some(body) = &mut self.body {
            body.zeroize();
        }
    }
}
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
            pass_through_redirects: false,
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
#[derive(Clone)]
pub struct EgressHttpClient {
    public_client: Client,
    fleet_gitea_client: Option<Client>,
    pinned_gitea: Option<PinnedGiteaTarget>,
    metrics: Arc<EdgeMetrics>,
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
        let ca = config.fleet_ca_pem.as_deref();
        let fleet_gitea_client = config
            .pinned_gitea
            .as_ref()
            .map(|p| {
                transport::build_client(resolver::PinnedGiteaResolver::new(p.clone(), dns), ca)
            })
            .transpose()?;
        Ok(Self {
            public_client,
            fleet_gitea_client,
            pinned_gitea: config.pinned_gitea,
            metrics: Arc::new(EdgeMetrics::new()),
        })
    }
    pub(crate) fn for_pinned_gitea_adapter(
        pinned: &PinnedGiteaTarget,
        ca_pem: Option<&[u8]>,
    ) -> Result<Self, EgressError> {
        let c =
            transport::build_client(resolver::StaticPinnedGiteaResolver(pinned.clone()), ca_pem)?;
        Ok(Self {
            public_client: c.clone(),
            fleet_gitea_client: Some(c),
            pinned_gitea: Some(pinned.clone()),
            metrics: Arc::new(EdgeMetrics::new()),
        })
    }
    pub fn metrics(&self) -> Arc<EdgeMetrics> {
        Arc::clone(&self.metrics)
    }
    pub async fn execute(
        &self,
        m: &IntegrationProviderManifest,
        req: EgressRequest,
        rl: &RateLimitScheduler,
    ) -> Result<EgressResponse, EgressError> {
        let (started, cid) = (Instant::now(), &req.correlation_id);
        let span = transport::outbound_span(&m.id, cid);
        let _p = rl
            .acquire(&m.id, req.scope_key.as_deref())
            .instrument(span.clone())
            .await
            .map_err(map_acquire_egress_err)
            .inspect_err(|e| transport::log_egress_err(&self.metrics, m, cid, started, e))?;
        let out = tokio::time::timeout(REQUEST_TIMEOUT, self.execute_inner(m, &req, rl))
            .instrument(span)
            .await
            .map_err(|_| EgressError::Timeout)
            .and_then(|r| r)
            .inspect_err(|e| transport::log_egress_err(&self.metrics, m, cid, started, e))?;
        let rec = (out.status, out.body.len() as u64);
        transport::emit_egress_ok(
            &self.metrics,
            EdgeOperationLabel::OutboundHttp,
            &m.id,
            rec,
            (started, cid),
        );
        Ok(out)
    }
    async fn execute_inner(
        &self,
        m: &IntegrationProviderManifest,
        req: &EgressRequest,
        rl: &RateLimitScheduler,
    ) -> Result<EgressResponse, EgressError> {
        let out = transport::run_redirect_chain(self, m, req, rl).await?;
        let (status, headers) = (out.resp.status().as_u16(), out.resp.headers().clone());
        let body = streaming::read_bounded_body(out.resp, req.max_response_bytes).await?;
        Ok(EgressResponse {
            status,
            headers,
            body,
            final_host: out.final_host,
            redirects_followed: out.redirects_followed,
        })
    }
    pub async fn stream_attachment(
        &self,
        m: &IntegrationProviderManifest,
        req: EgressRequest,
        filename: &str,
        sink: &mut dyn AttachmentSink,
        rl: &RateLimitScheduler,
    ) -> Result<DownloadedAttachment, SourceError> {
        let started = Instant::now();
        let _p = rl
            .acquire(&m.id, req.scope_key.as_deref())
            .await
            .map_err(map_acquire_att_err)?;
        let host = Url::parse(&req.url)
            .ok()
            .and_then(|u| u.host_str().map(str::to_owned))
            .unwrap_or_else(|| "invalid".into());
        let fut = self.stream_inner(m, &req, (filename, &host, started), sink, rl);
        match tokio::time::timeout(ATTACHMENT_TIMEOUT, fut).await {
            Ok(res) => res,
            Err(_) => {
                transport::log_egress_err(
                    &self.metrics,
                    m,
                    &req.correlation_id,
                    started,
                    &EgressError::Timeout,
                );
                Err(EgressError::Timeout.into_attachment_source_error(filename, &host))
            }
        }
    }
    async fn stream_inner(
        &self,
        m: &IntegrationProviderManifest,
        req: &EgressRequest,
        (filename, host, started): (&str, &str, Instant),
        sink: &mut dyn AttachmentSink,
        rl: &RateLimitScheduler,
    ) -> Result<DownloadedAttachment, SourceError> {
        let out = transport::run_redirect_chain(self, m, req, rl)
            .await
            .map_err(|e| {
                transport::log_egress_err(&self.metrics, m, &req.correlation_id, started, &e);
                e.into_attachment_source_error(filename, host)
            })?;
        let status = out.resp.status();
        transport::check_attachment_status(status, filename, out.sent_auth_on_final_hop)?;
        let dl =
            streaming::stream_attachment_response(out.resp, filename, req.max_response_bytes, sink)
                .await?;
        let rec = (status.as_u16(), dl.bytes_written);
        transport::emit_egress_ok(
            &self.metrics,
            EdgeOperationLabel::DownloadAttachment,
            &m.id,
            rec,
            (started, &req.correlation_id),
        );
        Ok(dl)
    }
    pub(super) fn pinned_gitea(&self) -> Option<&PinnedGiteaTarget> {
        self.pinned_gitea.as_ref()
    }
    pub(super) fn select_client(&self, pid: &str, host: &str, port: u16) -> &Client {
        let pinned = ip_guard::is_pinned_gitea_target(pid, host, port, self.pinned_gitea.as_ref());
        if pinned && let Some(fleet) = &self.fleet_gitea_client {
            return fleet;
        }
        &self.public_client
    }
}
fn map_acquire_egress_err(err: EdgeError) -> EgressError {
    match err {
        EdgeError::Source(SourceError::RateLimited { retry_after_at, .. }) => {
            EgressError::RateLimited { retry_after_at }
        }
        _ => EgressError::TransportFailed,
    }
}
fn map_acquire_att_err(err: EdgeError) -> SourceError {
    match err {
        EdgeError::Source(src @ SourceError::RateLimited { .. }) => src,
        _ => SourceError::ProviderUnreachable {
            status: None,
            message: "egress concurrency limiter unavailable".into(),
        },
    }
}
