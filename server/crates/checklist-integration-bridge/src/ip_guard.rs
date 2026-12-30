//! IP-range SSRF guard and host allowlist validation (§8.2).
use std::net::IpAddr;

use checklist_integration_core::IntegrationProviderManifest;
use reqwest::Url;

use crate::error::EgressError;
use crate::file_io::PinnedGiteaTarget;
pub use crate::protocol::is_disallowed_ip;

pub fn is_pinned_gitea_target(
    pid: &str,
    host: &str,
    port: u16,
    pinned: Option<&PinnedGiteaTarget>,
) -> bool {
    pid == "gitea" && pinned.is_some_and(|p| host.eq_ignore_ascii_case(&p.host) && port == p.port)
}

pub fn validate_resolved_ip(
    pid: &str,
    host: &str,
    port: u16,
    ip: IpAddr,
    pinned: Option<&PinnedGiteaTarget>,
) -> Result<(), EgressError> {
    if is_pinned_gitea_target(pid, host, port, pinned) && pinned.is_some_and(|p| ip == p.ip) {
        return Ok(());
    }
    (!is_disallowed_ip(ip))
        .then_some(())
        .ok_or(EgressError::SsrfBlocked)
}

pub fn validate_target_url(
    url: &Url,
    manifest: &IntegrationProviderManifest,
    configured_host: Option<&str>,
    pinned_gitea: Option<&PinnedGiteaTarget>,
) -> Result<(String, u16), EgressError> {
    let (raw_host, port) = validate_url_syntax(url)?;
    reject_ip_literal(raw_host)?;
    let host = raw_host.to_ascii_lowercase();
    validate_provider_host(&host, port, manifest, configured_host, pinned_gitea)?;
    Ok((host, port))
}

fn validate_url_syntax(url: &Url) -> Result<(&str, u16), EgressError> {
    if url.scheme() != "https" {
        return Err(EgressError::NonHttpsScheme);
    }
    let bad = !url.username().is_empty()
        || url.password().is_some()
        || url
            .as_str()
            .chars()
            .any(|c| c.is_control() || c.is_whitespace());
    if bad {
        return Err(EgressError::InvalidUrl);
    }
    let raw_host = url.host_str().ok_or(EgressError::InvalidUrl)?;
    let port = url.port_or_known_default().unwrap_or(443);
    (port != 0)
        .then_some((raw_host, port))
        .ok_or(EgressError::InvalidUrl)
}

fn reject_ip_literal(raw_host: &str) -> Result<(), EgressError> {
    let Ok(ip) = raw_host.trim_matches(['[', ']']).parse::<IpAddr>() else {
        return Ok(());
    };
    Err(if is_disallowed_ip(ip) {
        EgressError::SsrfBlocked
    } else {
        EgressError::HostDisallowed
    })
}

fn validate_provider_host(
    host: &str,
    port: u16,
    m: &IntegrationProviderManifest,
    cfg_host: Option<&str>,
    pinned: Option<&PinnedGiteaTarget>,
) -> Result<(), EgressError> {
    let eff = cfg_host.or_else(|| {
        (m.id == "gitea")
            .then(|| pinned.map(|p| p.host.as_str()))
            .flatten()
    });
    if !m.host_allowed(host, eff) {
        return Err(EgressError::HostDisallowed);
    }
    let wrong_port = m.id == "gitea"
        && pinned.is_some_and(|p| host.eq_ignore_ascii_case(&p.host) && port != p.port);
    (!wrong_port)
        .then_some(())
        .ok_or(EgressError::HostDisallowed)
}
