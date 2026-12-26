//! Post-DNS SSRF-validating `reqwest::dns::Resolve` implementations (§8.2).

#[cfg(test)]
use std::collections::HashMap;
use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use reqwest::dns::{Addrs, Name, Resolve, Resolving};

use crate::config::PinnedGiteaTarget;
use crate::egress::ip_guard::validate_resolved_ip;
use crate::error::EgressError;

const DNS_TIMEOUT: Duration = Duration::from_secs(5);

/// Boxed `Send` future returned by `DnsLookup`.
pub type DnsLookupFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Vec<IpAddr>, EgressError>> + Send + 'a>>;

/// Injectable DNS lookup abstraction wrapped by the SSRF-enforcing resolvers.
pub trait DnsLookup: Send + Sync {
    /// Resolve `host` to all IP addresses returned by DNS before any TCP connection opens.
    fn lookup<'a>(&'a self, host: &'a str, port: u16) -> DnsLookupFuture<'a>;
}

/// Production DNS lookup backed by `tokio::net::lookup_host` with a bounded timeout.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemDnsLookup;

impl DnsLookup for SystemDnsLookup {
    fn lookup<'a>(&'a self, host: &'a str, port: u16) -> DnsLookupFuture<'a> {
        Box::pin(system_dns_lookup(host, port))
    }
}

async fn system_dns_lookup(host: &str, port: u16) -> Result<Vec<IpAddr>, EgressError> {
    let lookup = tokio::net::lookup_host((host, port));
    let resolved = tokio::time::timeout(DNS_TIMEOUT, lookup)
        .await
        .map_err(|_| EgressError::Timeout)?
        .map_err(|_| EgressError::DnsFailed)?;
    let ips: Vec<IpAddr> = resolved.map(|addr| addr.ip()).collect();
    if ips.is_empty() {
        return Err(EgressError::DnsFailed);
    }
    Ok(ips)
}

/// `reqwest::dns::Resolve` for public providers rejecting every disallowed IP pre-connect.
pub(crate) struct PublicSsrfResolver {
    dns: Arc<dyn DnsLookup>,
    #[cfg(test)]
    test_dial_remap: Option<Arc<HashMap<String, SocketAddr>>>,
}

impl PublicSsrfResolver {
    pub(crate) fn new(dns: Arc<dyn DnsLookup>) -> Self {
        Self {
            dns,
            #[cfg(test)]
            test_dial_remap: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_test_dial_remap(
        dns: Arc<dyn DnsLookup>,
        remap: Arc<HashMap<String, SocketAddr>>,
    ) -> Self {
        Self {
            dns,
            test_dial_remap: Some(remap),
        }
    }
}

impl Resolve for PublicSsrfResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_ascii_lowercase();
        let dns = Arc::clone(&self.dns);
        #[cfg(test)]
        let remap = self.test_dial_remap.clone();
        #[cfg(test)]
        return Box::pin(resolve_public_host(dns, host, remap));
        #[cfg(not(test))]
        Box::pin(resolve_public_host(dns, host))
    }
}

async fn resolve_public_host(
    dns: Arc<dyn DnsLookup>,
    host: String,
    #[cfg(test)] remap: Option<Arc<HashMap<String, SocketAddr>>>,
) -> Result<Addrs, Box<dyn std::error::Error + Send + Sync>> {
    let ips = dns.lookup(&host, 443).await?;
    if ips.is_empty() {
        return Err(Box::new(EgressError::DnsFailed));
    }
    for ip in &ips {
        validate_resolved_ip("public", &host, 443, *ip, None)?;
    }
    #[cfg(test)]
    if let Some(local) = remap.as_deref().and_then(|table| table.get(&host)) {
        let addrs: Addrs = Box::new(std::iter::once(*local));
        return Ok(addrs);
    }
    let addrs: Addrs = Box::new(ips.into_iter().map(|ip| SocketAddr::new(ip, 0)));
    Ok(addrs)
}

/// `reqwest::dns::Resolve` strictly scoped to the single pinned Fleet Gitea host and IP.
pub(crate) struct PinnedGiteaResolver {
    pinned: PinnedGiteaTarget,
    dns: Arc<dyn DnsLookup>,
}

impl PinnedGiteaResolver {
    pub(crate) fn new(pinned: PinnedGiteaTarget, dns: Arc<dyn DnsLookup>) -> Self {
        Self { pinned, dns }
    }
}

impl Resolve for PinnedGiteaResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_ascii_lowercase();
        Box::pin(resolve_pinned_gitea(
            Arc::clone(&self.dns),
            self.pinned.clone(),
            host,
        ))
    }
}

async fn resolve_pinned_gitea(
    dns: Arc<dyn DnsLookup>,
    pinned: PinnedGiteaTarget,
    host: String,
) -> Result<Addrs, Box<dyn std::error::Error + Send + Sync>> {
    if !host.eq_ignore_ascii_case(&pinned.host) {
        return Err(Box::new(EgressError::HostDisallowed));
    }
    let ips = dns.lookup(&host, pinned.port).await?;
    if ips.is_empty() {
        return Err(Box::new(EgressError::DnsFailed));
    }
    for ip in &ips {
        validate_resolved_ip("gitea", &host, pinned.port, *ip, Some(&pinned))?;
        if *ip != pinned.ip {
            return Err(Box::new(EgressError::SsrfBlocked));
        }
    }
    let addrs: Addrs = Box::new(std::iter::once(SocketAddr::new(pinned.ip, pinned.port)));
    Ok(addrs)
}
