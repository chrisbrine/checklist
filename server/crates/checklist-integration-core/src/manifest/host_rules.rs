//! Host allowlist and DNS label validation rules (§1.2).

use crate::error::RegistryValidationError;
use crate::manifest::validate::check_field;
use crate::manifest::{HostMode, IntegrationProviderManifest};

pub(super) fn validate_hosts(
    manifest: &IntegrationProviderManifest,
) -> Result<(), RegistryValidationError> {
    let id = &manifest.id;
    let default_host = manifest.host.default_host.as_deref();
    check_field(
        id,
        manifest.host.mode == HostMode::Fixed && default_host.is_none(),
        "host.default_host",
        "fixed host mode requires default_host",
    )?;
    check_field(
        id,
        default_host.is_some_and(|h| !is_valid_hostname(h)),
        "host.default_host",
        "must be a valid lowercase hostname without scheme or path",
    )?;
    check_field(
        id,
        manifest.host_allowlist_templates.is_empty(),
        "host_allowlist_templates",
        "must not be empty",
    )?;
    for template in &manifest.host_allowlist_templates {
        check_field(
            id,
            !is_valid_allowlist_template(template, manifest.host.mode),
            "host_allowlist_templates",
            format!("invalid allowlist template: {template}"),
        )?;
    }
    let bad_default = default_host.is_some_and(|host| {
        !host_matches_allowlist(
            host,
            &manifest.host_allowlist_templates,
            manifest.host.mode,
            Some(host),
        )
    });
    check_field(
        id,
        bad_default,
        "host.default_host",
        "default_host must match host_allowlist_templates",
    )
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
    let Some(host) = strip_optional_port(authority) else {
        return false;
    };
    host_matches_allowlist(host, templates, mode, configured_host)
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

pub(super) fn strip_optional_port(authority: &str) -> Option<&str> {
    let Some((host, port)) = authority.split_once(':') else {
        return Some(authority);
    };
    let valid_port = !port.is_empty()
        && !port.starts_with('0')
        && port.bytes().all(|b| b.is_ascii_digit())
        && port.parse::<u16>().is_ok();
    valid_port.then_some(host)
}

fn is_valid_allowlist_template(template: &str, mode: HostMode) -> bool {
    if template == "{host}" {
        return mode == HostMode::Configurable;
    }
    if let Some(suffix) = template.strip_prefix("*.") {
        return is_valid_hostname(suffix);
    }
    is_valid_hostname(template)
}

fn is_valid_hostname(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 || host.starts_with('.') || host.ends_with('.') {
        return false;
    }
    let Some((_, tld)) = host.rsplit_once('.') else {
        return false;
    };
    is_valid_tld(tld) && host.split('.').all(is_valid_dns_label)
}

fn is_valid_tld(tld: &str) -> bool {
    if tld == "localhost" {
        return false;
    }
    (tld.len() >= 2 && tld.bytes().all(|b| b.is_ascii_lowercase()))
        || (tld.starts_with("xn--") && tld.len() > 4)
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
