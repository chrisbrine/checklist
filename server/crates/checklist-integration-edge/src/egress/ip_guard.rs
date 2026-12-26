//! IP-range SSRF guard and host allowlist validation (§8.2).

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use checklist_integration_core::IntegrationProviderManifest;
use reqwest::Url;

use crate::config::PinnedGiteaTarget;
use crate::error::EgressError;

/// True when `ip` falls in any non-public, loopback, private, link-local, CGNAT, ULA,
/// multicast, unspecified, documentation, benchmark, broadcast or IPv4-mapped IPv6 range (§8.2).
pub fn is_disallowed_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_disallowed_ipv4(v4),
        IpAddr::V6(v6) => is_disallowed_ipv6(v6),
    }
}

const DISALLOWED_V4_CIDRS: &[([u8; 4], u8)] = &[
    ([0, 0, 0, 0], 8),
    ([10, 0, 0, 0], 8),
    ([100, 64, 0, 0], 10),
    ([127, 0, 0, 0], 8),
    ([169, 254, 0, 0], 16),
    ([172, 16, 0, 0], 12),
    ([192, 0, 0, 0], 24),
    ([192, 0, 2, 0], 24),
    ([192, 88, 99, 0], 24),
    ([192, 168, 0, 0], 16),
    ([198, 18, 0, 0], 15),
    ([198, 51, 100, 0], 24),
    ([203, 0, 113, 0], 24),
    ([224, 0, 0, 0], 4),
    ([240, 0, 0, 0], 4),
];

const DISALLOWED_V6_CIDRS: &[([u16; 8], u8)] = &[
    ([0, 0, 0, 0, 0, 0, 0, 0], 96),
    ([0, 0, 0, 0, 0, 0xffff, 0, 0], 96),
    ([0x0064, 0xff9b, 0, 0, 0, 0, 0, 0], 96),
    ([0x0064, 0xff9b, 1, 0, 0, 0, 0, 0], 48),
    ([0x0100, 0, 0, 0, 0, 0, 0, 0], 64),
    ([0x2001, 0x0000, 0, 0, 0, 0, 0, 0], 32),
    ([0x2001, 0x0002, 0, 0, 0, 0, 0, 0], 48),
    ([0x2001, 0x0010, 0, 0, 0, 0, 0, 0], 28),
    ([0x2001, 0x0020, 0, 0, 0, 0, 0, 0], 28),
    ([0x2001, 0x0db8, 0, 0, 0, 0, 0, 0], 32),
    ([0x2002, 0, 0, 0, 0, 0, 0, 0], 16),
    ([0xfc00, 0, 0, 0, 0, 0, 0, 0], 7),
    ([0xfe80, 0, 0, 0, 0, 0, 0, 0], 10),
    ([0xfec0, 0, 0, 0, 0, 0, 0, 0], 10),
    ([0xff00, 0, 0, 0, 0, 0, 0, 0], 8),
];

fn is_disallowed_ipv4(v4: Ipv4Addr) -> bool {
    let bits = u32::from(v4);
    DISALLOWED_V4_CIDRS
        .iter()
        .any(|&(oct, p)| (bits & (!0u32 << (32 - p))) == u32::from_be_bytes(oct))
}

fn is_disallowed_ipv6(v6: Ipv6Addr) -> bool {
    let bits = u128::from(v6);
    DISALLOWED_V6_CIDRS
        .iter()
        .any(|&(seg, p)| (bits & (!0u128 << (128 - p))) == u128::from(Ipv6Addr::from(seg)))
}

/// True only when calling `gitea` targeting the exact operator-pinned Fleet Gitea host and port.
pub(super) fn is_pinned_gitea_target(
    provider_id: &str,
    host: &str,
    port: u16,
    pinned_gitea: Option<&PinnedGiteaTarget>,
) -> bool {
    provider_id == "gitea"
        && pinned_gitea
            .is_some_and(|pinned| host.eq_ignore_ascii_case(&pinned.host) && port == pinned.port)
}

/// Validate a resolved IP address against the SSRF policy and optional pinned Fleet Gitea exception.
pub fn validate_resolved_ip(
    provider_id: &str,
    host: &str,
    port: u16,
    ip: IpAddr,
    pinned_gitea: Option<&PinnedGiteaTarget>,
) -> Result<(), EgressError> {
    if is_pinned_gitea_target(provider_id, host, port, pinned_gitea)
        && pinned_gitea.is_some_and(|pinned| ip == pinned.ip)
    {
        return Ok(());
    }
    if is_disallowed_ip(ip) {
        return Err(EgressError::SsrfBlocked);
    }
    Ok(())
}

/// Validate an outbound HTTPS URL against scheme rules, IP-literal SSRF checks and the active
/// provider's `host_allowlist_templates`. Returns lowercase `(host, port)`.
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
    let has_bad_chars = url
        .as_str()
        .chars()
        .any(|c| c.is_control() || c.is_whitespace());
    if !url.username().is_empty() || url.password().is_some() || has_bad_chars {
        return Err(EgressError::InvalidUrl);
    }
    let raw_host = url.host_str().ok_or(EgressError::InvalidUrl)?;
    let port = url.port_or_known_default().unwrap_or(443);
    if port == 0 {
        return Err(EgressError::InvalidUrl);
    }
    Ok((raw_host, port))
}

fn reject_ip_literal(raw_host: &str) -> Result<(), EgressError> {
    let unbracketed = raw_host.trim_matches(['[', ']']);
    if let Ok(ip) = unbracketed.parse::<IpAddr>() {
        return Err(if is_disallowed_ip(ip) {
            EgressError::SsrfBlocked
        } else {
            EgressError::HostDisallowed
        });
    }
    Ok(())
}

fn validate_provider_host(
    host: &str,
    port: u16,
    manifest: &IntegrationProviderManifest,
    configured_host: Option<&str>,
    pinned_gitea: Option<&PinnedGiteaTarget>,
) -> Result<(), EgressError> {
    let effective_configured = configured_host.or_else(|| {
        (manifest.id == "gitea")
            .then(|| pinned_gitea.map(|p| p.host.as_str()))
            .flatten()
    });
    if !manifest.host_allowed(host, effective_configured) {
        return Err(EgressError::HostDisallowed);
    }
    if manifest.id == "gitea"
        && let Some(pinned) = pinned_gitea
        && host.eq_ignore_ascii_case(&pinned.host)
        && port != pinned.port
    {
        return Err(EgressError::HostDisallowed);
    }
    Ok(())
}
