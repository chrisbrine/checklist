//! Host allowlist and DNS label validation rules (§1.2).

use crate::error::RegistryValidationError;
use crate::manifest::validate::check_field;
use crate::manifest::{HostMode, IntegrationProviderManifest};

pub(super) fn validate_hosts(
    m: &IntegrationProviderManifest,
) -> Result<(), RegistryValidationError> {
    let default_host = m.host.default_host.as_deref();
    for (bad, field, msg) in [
        (
            m.host.mode == HostMode::Fixed && default_host.is_none(),
            "host.default_host",
            "fixed host mode requires default_host",
        ),
        (
            default_host.is_some_and(|h| !is_valid_hostname(h)),
            "host.default_host",
            "must be a valid lowercase hostname without scheme or path",
        ),
        (
            m.host_allowlist_templates.is_empty(),
            "host_allowlist_templates",
            "must not be empty",
        ),
    ] {
        check_field(&m.id, bad, field, msg)?;
    }
    for template in &m.host_allowlist_templates {
        check_field(
            &m.id,
            !is_valid_allowlist_template(template, m.host.mode),
            "host_allowlist_templates",
            format!("invalid allowlist template: {template}"),
        )?;
    }
    let bad_default = default_host.is_some_and(|h| {
        !host_matches_allowlist(h, &m.host_allowlist_templates, m.host.mode, Some(h))
    });
    check_field(
        &m.id,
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
    let Some(rest) = url.strip_prefix("https://").filter(|r| !r.is_empty()) else {
        return false;
    };
    if url.chars().any(|ch| ch.is_control() || ch.is_whitespace()) {
        return false;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    strip_optional_port(authority)
        .is_some_and(|host| host_matches_allowlist(host, templates, mode, configured_host))
}

pub(super) fn host_matches_allowlist(
    candidate: &str,
    templates: &[String],
    mode: HostMode,
    configured_host: Option<&str>,
) -> bool {
    let candidate = candidate.to_ascii_lowercase();
    is_valid_hostname(&candidate)
        && templates
            .iter()
            .any(|t| template_matches(&candidate, t, mode, configured_host))
}

fn template_matches(
    candidate: &str,
    template: &str,
    mode: HostMode,
    configured_host: Option<&str>,
) -> bool {
    if template == "{host}" {
        mode == HostMode::Configurable
            && configured_host.is_some_and(|h| h.eq_ignore_ascii_case(candidate))
    } else if let Some(suffix) = template.strip_prefix("*.") {
        candidate
            .strip_suffix(suffix)
            .and_then(|p| p.strip_suffix('.'))
            .is_some_and(|sub| !sub.is_empty())
    } else {
        template.eq_ignore_ascii_case(candidate)
    }
}

pub(super) fn strip_optional_port(authority: &str) -> Option<&str> {
    let Some((host, port)) = authority.split_once(':') else {
        return Some(authority);
    };
    let valid = !port.is_empty()
        && !port.starts_with('0')
        && port.bytes().all(|b| b.is_ascii_digit())
        && port.parse::<u16>().is_ok();
    valid.then_some(host)
}

fn is_valid_allowlist_template(template: &str, mode: HostMode) -> bool {
    if template == "{host}" {
        mode == HostMode::Configurable
    } else {
        is_valid_hostname(template.strip_prefix("*.").unwrap_or(template))
    }
}

fn is_valid_hostname(host: &str) -> bool {
    let valid_len =
        !host.is_empty() && host.len() <= 253 && !host.starts_with('.') && !host.ends_with('.');
    let Some((_, tld)) = valid_len.then(|| host.rsplit_once('.')).flatten() else {
        return false;
    };
    let tld_ok = tld != "localhost"
        && ((tld.len() >= 2 && tld.bytes().all(|b| b.is_ascii_lowercase()))
            || (tld.starts_with("xn--") && tld.len() > 4));
    tld_ok && host.split('.').all(is_valid_dns_label)
}

fn is_valid_dns_label(label: &str) -> bool {
    let b = label.as_bytes();
    (1..=63).contains(&b.len())
        && b[0] != b'-'
        && b[b.len() - 1] != b'-'
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}
