//! Post-DNS SSRF-validating `reqwest::dns::Resolve` implementations (§8.2).

#[cfg(test)]
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::{future::Future, pin::Pin, sync::Arc, time::Duration};

use reqwest::dns::{Addrs, Name, Resolve, Resolving};

use crate::config::PinnedGiteaTarget;
use crate::egress::ip_guard::validate_resolved_ip;
use crate::error::EgressError;

const DNS_TIMEOUT: Duration = Duration::from_secs(5);

pub type DnsLookupFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Vec<IpAddr>, EgressError>> + Send + 'a>>;

pub trait DnsLookup: Send + Sync {
    fn lookup<'a>(&'a self, host: &'a str, port: u16) -> DnsLookupFuture<'a>;
}

#[derive(Clone, Copy, Debug, Default)]
pub struct SystemDnsLookup;

impl DnsLookup for SystemDnsLookup {
    fn lookup<'a>(&'a self, host: &'a str, port: u16) -> DnsLookupFuture<'a> {
        Box::pin(system_dns_lookup(host, port))
    }
}

async fn system_dns_lookup(host: &str, port: u16) -> Result<Vec<IpAddr>, EgressError> {
    let resolved = tokio::time::timeout(DNS_TIMEOUT, tokio::net::lookup_host((host, port)))
        .await
        .map_err(|_| EgressError::Timeout)?
        .map_err(|_| EgressError::DnsFailed)?;
    let ips: Vec<IpAddr> = resolved.map(|a| a.ip()).collect();
    (!ips.is_empty())
        .then_some(ips)
        .ok_or(EgressError::DnsFailed)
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
        let (host, dns) = (name.as_str().to_ascii_lowercase(), Arc::clone(&self.dns));
        #[cfg(test)]
        return Box::pin(resolve_public_host(dns, host, self.test_dial_remap.clone()));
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
    if let Some(local) = remap.as_deref().and_then(|t| t.get(&host)) {
        return Ok(Box::new(std::iter::once(*local)));
    }
    Ok(Box::new(ips.into_iter().map(|ip| SocketAddr::new(ip, 0))))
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
    Ok(Box::new(std::iter::once(SocketAddr::new(
        pinned.ip,
        pinned.port,
    ))))
}

/// Static pinned `reqwest::dns::Resolve` for `GiteaIssueSource`: resolves ONLY `pinned.host` to
/// `(pinned.ip, pinned.port)` and refuses every other hostname with `HostDisallowed` (zero DNS).
pub(crate) struct StaticPinnedGiteaResolver(pub(crate) PinnedGiteaTarget);

impl Resolve for StaticPinnedGiteaResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let addr = SocketAddr::new(self.0.ip, self.0.port);
        let res: Result<Addrs, Box<dyn std::error::Error + Send + Sync>> =
            if name.as_str().eq_ignore_ascii_case(&self.0.host) {
                Ok(Box::new(std::iter::once(addr)))
            } else {
                Err(Box::new(EgressError::HostDisallowed))
            };
        Box::pin(async move { res })
    }
}
