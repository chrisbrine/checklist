//! Strict manifest identity, capability, rate-limit and state-label validation (§1.2).

use std::collections::BTreeSet;

use crate::error::RegistryValidationError;
use crate::manifest::{IntegrationProviderManifest, REGISTRY_VERSION};
use crate::manifest::{host_rules, setup_rules};
use crate::model::NormalizedExternalState;

pub(super) use host_rules::{host_matches_allowlist, url_matches_allowlist};

const MAX_DISPLAY_NAME_CHARS: usize = 64;
const MAX_SUMMARY_CHARS: usize = 120;
const MAX_CONCURRENT_REQUESTS: u32 = 16;
const MAX_DEFAULT_PAGE_SIZE: u32 = 250;

pub(super) fn validate_manifest(
    manifest: &IntegrationProviderManifest,
) -> Result<(), RegistryValidationError> {
    if manifest.registry_version != REGISTRY_VERSION {
        return Err(RegistryValidationError::UnsupportedRegistryVersion {
            provider_id: manifest.id.clone(),
            found: manifest.registry_version,
            expected: REGISTRY_VERSION,
        });
    }
    validate_identity(manifest)?;
    validate_display_fields(manifest)?;
    host_rules::validate_hosts(manifest)?;
    validate_api_and_credentials(manifest)?;
    validate_capabilities_and_limits(manifest)?;
    setup_rules::validate_setup_methods(manifest)?;
    validate_actions_and_states(manifest)?;
    Ok(())
}

fn validate_identity(
    manifest: &IntegrationProviderManifest,
) -> Result<(), RegistryValidationError> {
    check_field(
        &manifest.id,
        !is_valid_provider_id(&manifest.id),
        "id",
        "must match ^[a-z0-9][a-z0-9_-]{0,63}$",
    )?;
    check_field(
        &manifest.id,
        !is_valid_semver(&manifest.adapter_version),
        "adapter_version",
        "must be a valid semver string (major.minor.patch)",
    )
}

fn validate_display_fields(
    manifest: &IntegrationProviderManifest,
) -> Result<(), RegistryValidationError> {
    require_bounded_text(
        &manifest.id,
        "display_name",
        &manifest.display_name,
        MAX_DISPLAY_NAME_CHARS,
    )?;
    require_bounded_text(
        &manifest.id,
        "summary",
        &manifest.summary,
        MAX_SUMMARY_CHARS,
    )?;
    for (field, value) in [
        ("item_noun.singular", &manifest.item_noun.singular),
        ("item_noun.plural", &manifest.item_noun.plural),
        ("scope_noun.singular", &manifest.scope_noun.singular),
        ("scope_noun.plural", &manifest.scope_noun.plural),
        ("scope_placeholder", &manifest.scope_placeholder),
        ("default_triage_name", &manifest.default_triage_name),
    ] {
        require_non_empty(&manifest.id, field, value)?;
    }
    Ok(())
}

fn validate_api_and_credentials(
    manifest: &IntegrationProviderManifest,
) -> Result<(), RegistryValidationError> {
    require_non_empty(
        &manifest.id,
        "api_version_pin.version_value",
        &manifest.api_version_pin.version_value,
    )?;
    let bad_hdr = manifest
        .api_version_pin
        .header_name
        .as_deref()
        .is_some_and(|h| !is_valid_header_name(h));
    check_field(
        &manifest.id,
        bad_hdr,
        "api_version_pin.header_name",
        "must be a valid HTTP header token",
    )?;
    check_field(
        &manifest.id,
        manifest.credential_kinds.is_empty(),
        "credential_kinds",
        "must not be empty",
    )?;
    let mut seen = BTreeSet::new();
    for kind in &manifest.credential_kinds {
        check_field(
            &manifest.id,
            !seen.insert(*kind),
            "credential_kinds",
            "duplicate credential kind",
        )?;
    }
    Ok(())
}

fn validate_capabilities_and_limits(
    manifest: &IntegrationProviderManifest,
) -> Result<(), RegistryValidationError> {
    let c = manifest.capabilities;
    let h = &manifest.rate_limit_hints;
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
        check_field(&manifest.id, invalid, field, reason)?;
    }
    Ok(())
}

fn validate_actions_and_states(
    manifest: &IntegrationProviderManifest,
) -> Result<(), RegistryValidationError> {
    let mut seen_actions = BTreeSet::new();
    for action in &manifest.actions {
        for (field, val) in [
            ("actions.id", &action.id),
            ("actions.label", &action.label),
            ("actions.help", &action.help),
        ] {
            require_non_empty(&manifest.id, field, val)?;
        }
        check_field(
            &manifest.id,
            !seen_actions.insert(action.id.as_str()),
            "actions.id",
            format!("duplicate action descriptor id: {}", action.id),
        )?;
    }
    for state in NormalizedExternalState::ALL {
        let label = manifest.state_labels.get(&state).ok_or_else(|| {
            RegistryValidationError::invalid(
                &manifest.id,
                "state_labels",
                format!("missing label for normalized state {state:?}"),
            )
        })?;
        require_non_empty(&manifest.id, "state_labels", label)?;
    }
    Ok(())
}

fn is_valid_provider_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 64
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_' || *b == b'-')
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
        && parts.iter().all(|part| {
            !part.is_empty()
                && part.bytes().all(|b| b.is_ascii_digit())
                && (part.len() == 1 || !part.starts_with('0'))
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
            let numeric_ok = allow_leading_zero
                || part.len() == 1
                || !part.starts_with('0')
                || !part.bytes().all(|b| b.is_ascii_digit());
            chars_ok && numeric_ok
        })
}

fn is_valid_header_name(header: &str) -> bool {
    !header.is_empty()
        && header.len() <= 128
        && header
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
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
