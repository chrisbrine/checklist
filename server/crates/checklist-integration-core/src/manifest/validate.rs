//! Strict manifest identity, capability, rate-limit and state-label validation (§1.2).
use crate::error::RegistryValidationError;
use crate::manifest::{IntegrationProviderManifest, REGISTRY_VERSION, host_rules, setup_rules};
use crate::model::NormalizedExternalState;
use std::collections::BTreeSet;

pub(super) use host_rules::{host_matches_allowlist, url_matches_allowlist};

const MAX_DISPLAY_NAME_CHARS: usize = 64;
const MAX_SUMMARY_CHARS: usize = 120;
const MAX_CONCURRENT_REQUESTS: u32 = 16;
const MAX_DEFAULT_PAGE_SIZE: u32 = 250;

pub(super) fn validate_manifest(
    m: &IntegrationProviderManifest,
) -> Result<(), RegistryValidationError> {
    if m.registry_version != REGISTRY_VERSION {
        return Err(RegistryValidationError::UnsupportedRegistryVersion {
            provider_id: m.id.clone(),
            found: m.registry_version,
            expected: REGISTRY_VERSION,
        });
    }
    check_field(
        &m.id,
        !is_valid_provider_id(&m.id),
        "id",
        "must match ^[a-z0-9][a-z0-9_-]{0,63}$",
    )?;
    check_field(
        &m.id,
        !is_valid_semver(&m.adapter_version),
        "adapter_version",
        "must be a valid semver string (major.minor.patch)",
    )?;
    validate_display_fields(m)?;
    host_rules::validate_hosts(m)?;
    validate_api_and_credentials(m)?;
    validate_capabilities_and_limits(m)?;
    setup_rules::validate_setup_methods(m)?;
    validate_actions_and_states(m)
}

fn validate_display_fields(m: &IntegrationProviderManifest) -> Result<(), RegistryValidationError> {
    require_bounded_text(
        &m.id,
        "display_name",
        &m.display_name,
        MAX_DISPLAY_NAME_CHARS,
    )?;
    require_bounded_text(&m.id, "summary", &m.summary, MAX_SUMMARY_CHARS)?;
    for (field, value) in [
        ("item_noun.singular", &m.item_noun.singular),
        ("item_noun.plural", &m.item_noun.plural),
        ("scope_noun.singular", &m.scope_noun.singular),
        ("scope_noun.plural", &m.scope_noun.plural),
        ("scope_placeholder", &m.scope_placeholder),
        ("default_triage_name", &m.default_triage_name),
    ] {
        require_non_empty(&m.id, field, value)?;
    }
    Ok(())
}

fn validate_api_and_credentials(
    m: &IntegrationProviderManifest,
) -> Result<(), RegistryValidationError> {
    require_non_empty(
        &m.id,
        "api_version_pin.version_value",
        &m.api_version_pin.version_value,
    )?;
    let bad_hdr = m
        .api_version_pin
        .header_name
        .as_deref()
        .is_some_and(|h| !is_valid_header_name(h));
    check_field(
        &m.id,
        bad_hdr,
        "api_version_pin.header_name",
        "must be a valid HTTP header token",
    )?;
    check_field(
        &m.id,
        m.credential_kinds.is_empty(),
        "credential_kinds",
        "must not be empty",
    )?;
    let mut seen = BTreeSet::new();
    for kind in &m.credential_kinds {
        check_field(
            &m.id,
            !seen.insert(*kind),
            "credential_kinds",
            "duplicate credential kind",
        )?;
    }
    Ok(())
}

fn validate_capabilities_and_limits(
    m: &IntegrationProviderManifest,
) -> Result<(), RegistryValidationError> {
    let (c, h) = (m.capabilities, &m.rate_limit_hints);
    let bad_reset = h
        .reset_header
        .as_deref()
        .is_some_and(|hdr| !is_valid_header_name(hdr));
    let rules = [
        (!c.intake, "capabilities.intake", "must declare intake"),
        (
            c.close_not_planned && !c.close,
            "capabilities.close_not_planned",
            "requires capabilities.close",
        ),
        (
            c.reopen && !c.close,
            "capabilities.reopen",
            "requires capabilities.close",
        ),
        (
            (c.resolve_in_commit || c.resolve_in_next_release) && !c.resolve,
            "capabilities.resolve",
            "resolve variants require capabilities.resolve",
        ),
        (
            c.unresolve && !c.resolve,
            "capabilities.unresolve",
            "requires capabilities.resolve",
        ),
        (
            h.max_concurrent_requests == 0 || h.max_concurrent_requests > MAX_CONCURRENT_REQUESTS,
            "rate_limit_hints.max_concurrent_requests",
            "must be in 1..=16",
        ),
        (
            h.default_page_size == 0 || h.default_page_size > MAX_DEFAULT_PAGE_SIZE,
            "rate_limit_hints.default_page_size",
            "must be in 1..=250",
        ),
        (
            h.supports_etag != c.conditional_etag,
            "rate_limit_hints.supports_etag",
            "must match capabilities.conditional_etag",
        ),
        (
            bad_reset,
            "rate_limit_hints.reset_header",
            "must be a valid HTTP header token",
        ),
    ];
    for (invalid, field, reason) in rules {
        check_field(&m.id, invalid, field, reason)?;
    }
    Ok(())
}

fn validate_actions_and_states(
    m: &IntegrationProviderManifest,
) -> Result<(), RegistryValidationError> {
    let mut seen_actions = BTreeSet::new();
    for action in &m.actions {
        for (field, val) in [
            ("actions.id", &action.id),
            ("actions.label", &action.label),
            ("actions.help", &action.help),
        ] {
            require_non_empty(&m.id, field, val)?;
        }
        check_field(
            &m.id,
            !seen_actions.insert(action.id.as_str()),
            "actions.id",
            format!("duplicate action descriptor id: {}", action.id),
        )?;
    }
    for state in NormalizedExternalState::ALL {
        let label = m.state_labels.get(&state).ok_or_else(|| {
            RegistryValidationError::invalid(
                &m.id,
                "state_labels",
                format!("missing label for normalized state {state:?}"),
            )
        })?;
        require_non_empty(&m.id, "state_labels", label)?;
    }
    Ok(())
}

pub(crate) fn is_valid_provider_id(id: &str) -> bool {
    let b = id.as_bytes();
    !b.is_empty()
        && b.len() <= 64
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b[1..]
            .iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(*c, b'_' | b'-'))
}

fn is_valid_semver(version: &str) -> bool {
    let (before_build, build) = version
        .split_once('+')
        .map_or((version, None), |(h, m)| (h, Some(m)));
    let (core, pre) = before_build
        .split_once('-')
        .map_or((before_build, None), |(h, p)| (h, Some(p)));
    let parts: Vec<&str> = core.split('.').collect();
    let core_ok = parts.len() == 3
        && parts.iter().all(|p| {
            !p.is_empty()
                && p.bytes().all(|b| b.is_ascii_digit())
                && (p.len() == 1 || !p.starts_with('0'))
        });
    core_ok
        && pre.is_none_or(|p| is_valid_semver_idents(p, false))
        && build.is_none_or(|b| is_valid_semver_idents(b, true))
}

fn is_valid_semver_idents(raw: &str, allow_leading_zero: bool) -> bool {
    !raw.is_empty()
        && raw.split('.').all(|part| {
            let chars_ok =
                !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
            let num_ok = allow_leading_zero
                || part.len() == 1
                || !part.starts_with('0')
                || !part.bytes().all(|b| b.is_ascii_digit());
            chars_ok && num_ok
        })
}

fn is_valid_header_name(header: &str) -> bool {
    !header.is_empty()
        && header.len() <= 128
        && header
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

pub(super) fn check_field(
    provider_id: &str,
    invalid: bool,
    field: &'static str,
    reason: impl Into<String>,
) -> Result<(), RegistryValidationError> {
    if invalid {
        Err(RegistryValidationError::invalid(provider_id, field, reason))
    } else {
        Ok(())
    }
}

pub(super) fn require_non_empty(
    provider_id: &str,
    field: &'static str,
    value: &str,
) -> Result<(), RegistryValidationError> {
    check_field(
        provider_id,
        value.trim().is_empty() || value.chars().any(char::is_control),
        field,
        "must be non-empty without control characters",
    )
}

fn require_bounded_text(
    provider_id: &str,
    field: &'static str,
    value: &str,
    max_chars: usize,
) -> Result<(), RegistryValidationError> {
    require_non_empty(provider_id, field, value)?;
    check_field(
        provider_id,
        value.chars().count() > max_chars,
        field,
        format!("exceeds {max_chars} characters"),
    )
}
