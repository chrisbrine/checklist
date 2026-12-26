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
    if !is_valid_provider_id(&manifest.id) {
        return Err(RegistryValidationError::invalid(
            &manifest.id,
            "id",
            "must match ^[a-z0-9][a-z0-9_-]{0,63}$",
        ));
    }
    if !is_valid_semver(&manifest.adapter_version) {
        return Err(RegistryValidationError::invalid(
            &manifest.id,
            "adapter_version",
            "must be a valid semver string (major.minor.patch)",
        ));
    }
    Ok(())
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
    require_non_empty(
        &manifest.id,
        "item_noun.singular",
        &manifest.item_noun.singular,
    )?;
    require_non_empty(&manifest.id, "item_noun.plural", &manifest.item_noun.plural)?;
    require_non_empty(
        &manifest.id,
        "scope_noun.singular",
        &manifest.scope_noun.singular,
    )?;
    require_non_empty(
        &manifest.id,
        "scope_noun.plural",
        &manifest.scope_noun.plural,
    )?;
    require_non_empty(
        &manifest.id,
        "scope_placeholder",
        &manifest.scope_placeholder,
    )?;
    require_non_empty(
        &manifest.id,
        "default_triage_name",
        &manifest.default_triage_name,
    )?;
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
    if let Some(header) = &manifest.api_version_pin.header_name
        && !is_valid_header_name(header)
    {
        return Err(RegistryValidationError::invalid(
            &manifest.id,
            "api_version_pin.header_name",
            "must be a valid HTTP header token",
        ));
    }
    if manifest.credential_kinds.is_empty() {
        return Err(RegistryValidationError::invalid(
            &manifest.id,
            "credential_kinds",
            "must not be empty",
        ));
    }
    let mut seen = BTreeSet::new();
    for kind in &manifest.credential_kinds {
        if !seen.insert(*kind) {
            return Err(RegistryValidationError::invalid(
                &manifest.id,
                "credential_kinds",
                "duplicate credential kind",
            ));
        }
    }
    Ok(())
}

fn validate_capabilities_and_limits(
    manifest: &IntegrationProviderManifest,
) -> Result<(), RegistryValidationError> {
    let caps = manifest.capabilities;
    if !caps.intake {
        return Err(RegistryValidationError::invalid(
            &manifest.id,
            "capabilities.intake",
            "issue source providers must declare intake capability",
        ));
    }
    if caps.close_not_planned && !caps.close {
        return Err(RegistryValidationError::invalid(
            &manifest.id,
            "capabilities.close_not_planned",
            "requires capabilities.close",
        ));
    }
    if (caps.resolve_in_commit || caps.resolve_in_next_release) && !caps.resolve {
        return Err(RegistryValidationError::invalid(
            &manifest.id,
            "capabilities.resolve",
            "resolve_in_commit and resolve_in_next_release require capabilities.resolve",
        ));
    }
    validate_rate_limit_hints(manifest)
}

fn validate_rate_limit_hints(
    manifest: &IntegrationProviderManifest,
) -> Result<(), RegistryValidationError> {
    let hints = &manifest.rate_limit_hints;
    if hints.max_concurrent_requests == 0 || hints.max_concurrent_requests > MAX_CONCURRENT_REQUESTS
    {
        return Err(RegistryValidationError::invalid(
            &manifest.id,
            "rate_limit_hints.max_concurrent_requests",
            "must be in 1..=16",
        ));
    }
    if hints.default_page_size == 0 || hints.default_page_size > MAX_DEFAULT_PAGE_SIZE {
        return Err(RegistryValidationError::invalid(
            &manifest.id,
            "rate_limit_hints.default_page_size",
            "must be in 1..=250",
        ));
    }
    if hints.supports_etag != manifest.capabilities.conditional_etag {
        return Err(RegistryValidationError::invalid(
            &manifest.id,
            "rate_limit_hints.supports_etag",
            "must match capabilities.conditional_etag",
        ));
    }
    if let Some(header) = &hints.reset_header
        && !is_valid_header_name(header)
    {
        return Err(RegistryValidationError::invalid(
            &manifest.id,
            "rate_limit_hints.reset_header",
            "must be a valid HTTP header token",
        ));
    }
    Ok(())
}

fn validate_actions_and_states(
    manifest: &IntegrationProviderManifest,
) -> Result<(), RegistryValidationError> {
    let mut seen_actions = BTreeSet::new();
    for action in &manifest.actions {
        require_non_empty(&manifest.id, "actions.id", &action.id)?;
        require_non_empty(&manifest.id, "actions.label", &action.label)?;
        require_non_empty(&manifest.id, "actions.help", &action.help)?;
        if !seen_actions.insert(action.id.as_str()) {
            return Err(RegistryValidationError::invalid(
                &manifest.id,
                "actions.id",
                format!("duplicate action descriptor id: {}", action.id),
            ));
        }
    }
    for state in NormalizedExternalState::ALL {
        let Some(label) = manifest.state_labels.get(&state) else {
            return Err(RegistryValidationError::invalid(
                &manifest.id,
                "state_labels",
                format!("missing label for normalized state {state:?}"),
            ));
        };
        require_non_empty(&manifest.id, "state_labels", label)?;
    }
    Ok(())
}

fn is_valid_provider_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 {
        return false;
    }
    let first = bytes[0];
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return false;
    }
    bytes[1..]
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_' || *b == b'-')
}

fn is_valid_semver(version: &str) -> bool {
    let core = version.split(['-', '+']).next().unwrap_or_default();
    let mut parts = core.split('.');
    let Some(major) = parts.next() else {
        return false;
    };
    let Some(minor) = parts.next() else {
        return false;
    };
    let Some(patch) = parts.next() else {
        return false;
    };
    parts.next().is_none()
        && [major, minor, patch]
            .iter()
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
}

fn is_valid_header_name(header: &str) -> bool {
    !header.is_empty()
        && header.len() <= 128
        && header
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

pub(super) fn require_non_empty(
    provider_id: &str,
    field: &'static str,
    value: &str,
) -> Result<(), RegistryValidationError> {
    if value.trim().is_empty() || value.chars().any(char::is_control) {
        return Err(RegistryValidationError::invalid(
            provider_id,
            field,
            "must be non-empty without control characters",
        ));
    }
    Ok(())
}

fn require_bounded_text(
    provider_id: &str,
    field: &'static str,
    value: &str,
    max_chars: usize,
) -> Result<(), RegistryValidationError> {
    require_non_empty(provider_id, field, value)?;
    if value.chars().count() > max_chars {
        return Err(RegistryValidationError::invalid(
            provider_id,
            field,
            format!("exceeds {max_chars} characters"),
        ));
    }
    Ok(())
}
