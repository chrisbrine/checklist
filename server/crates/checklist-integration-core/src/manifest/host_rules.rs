//! Host allowlist and DNS label validation rules (§1.2).

use crate::error::RegistryValidationError;
use crate::manifest::{HostMode, IntegrationProviderManifest};

pub(super) fn validate_hosts(
    manifest: &IntegrationProviderManifest,
) -> Result<(), RegistryValidationError> {
    match (manifest.host.mode, manifest.host.default_host.as_deref()) {
        (HostMode::Fixed, None) => {
            return Err(RegistryValidationError::invalid(
                &manifest.id,
                "host.default_host",
                "fixed host mode requires default_host",
            ));
        }
        (_, Some(host)) if !is_valid_hostname(host) => {
            return Err(RegistryValidationError::invalid(
                &manifest.id,
                "host.default_host",
                "must be a valid lowercase hostname without scheme or path",
            ));
        }
        _ => {}
    }
    if manifest.host_allowlist_templates.is_empty() {
        return Err(RegistryValidationError::invalid(
            &manifest.id,
            "host_allowlist_templates",
            "must not be empty",
        ));
    }
    for template in &manifest.host_allowlist_templates {
        if !is_valid_allowlist_template(template, manifest.host.mode) {
            return Err(RegistryValidationError::invalid(
                &manifest.id,
                "host_allowlist_templates",
                format!("invalid allowlist template: {template}"),
            ));
        }
    }
    Ok(())
}

pub(super) fn url_matches_allowlist(
    url: &str,
    templates: &[String],
    mode: HostMode,
    configured_host: Option<&str>,
) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    if rest.is_empty() || url.chars().any(|ch| ch.is_control() || ch.is_whitespace()) {
        return false;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    host_matches_allowlist(
        strip_optional_port(authority),
        templates,
        mode,
        configured_host,
    )
}

pub(super) fn host_matches_allowlist(
    candidate: &str,
    templates: &[String],
    mode: HostMode,
    configured_host: Option<&str>,
) -> bool {
    let candidate = candidate.to_ascii_lowercase();
    if !is_valid_hostname(&candidate) {
        return false;
    }
    templates
        .iter()
        .any(|template| template_matches(&candidate, template, mode, configured_host))
}

fn template_matches(
    candidate: &str,
    template: &str,
    mode: HostMode,
    configured_host: Option<&str>,
) -> bool {
    if template == "{host}" {
        return mode == HostMode::Configurable
            && configured_host.is_some_and(|host| host.eq_ignore_ascii_case(candidate));
    }
    if let Some(suffix) = template.strip_prefix("*.") {
        return candidate
            .strip_suffix(suffix)
            .and_then(|prefix| prefix.strip_suffix('.'))
            .is_some_and(|sub| !sub.is_empty());
    }
    template.eq_ignore_ascii_case(candidate)
}

pub(super) fn strip_optional_port(authority: &str) -> &str {
    match authority.rsplit_once(':') {
        Some((host, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => host,
        _ => authority,
    }
}

fn is_valid_allowlist_template(template: &str, mode: HostMode) -> bool {
    if template == "{host}" {
        return mode == HostMode::Configurable;
    }
    if let Some(suffix) = template.strip_prefix("*.") {
        return suffix.contains('.') && is_valid_hostname(suffix);
    }
    is_valid_hostname(template)
}

fn is_valid_hostname(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 || host.starts_with('.') || host.ends_with('.') {
        return false;
    }
    host.split('.').all(is_valid_dns_label)
}

fn is_valid_dns_label(label: &str) -> bool {
    let bytes = label.as_bytes();
    if bytes.is_empty() || bytes.len() > 63 {
        return false;
    }
    if bytes[0] == b'-' || bytes[bytes.len() - 1] == b'-' {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}
