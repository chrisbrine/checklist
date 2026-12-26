//! Setup method, input, permission and settings URL template validation (§1.2).

use std::collections::BTreeSet;

use crate::error::RegistryValidationError;
use crate::manifest::host_rules::{host_matches_allowlist, strip_optional_port};
use crate::manifest::validate::{check_field, require_non_empty};
use crate::manifest::{
    CredentialKind, HostMode, IntegrationProviderManifest, SetupInputKind, SetupMethodDescriptor,
    SetupMethodKind,
};

const MAX_SETUP_STEPS: usize = 5;
const SETTINGS_URL_FIELD: &str = "setup_methods.settings_page.url_template";

pub(super) fn validate_setup_methods(
    manifest: &IntegrationProviderManifest,
) -> Result<(), RegistryValidationError> {
    check_field(
        &manifest.id,
        manifest.setup_methods.is_empty(),
        "setup_methods",
        "must not be empty",
    )?;
    let mut seen_kinds = BTreeSet::new();
    for method in &manifest.setup_methods {
        check_field(
            &manifest.id,
            !seen_kinds.insert(method.kind),
            "setup_methods",
            "duplicate setup method kind",
        )?;
        validate_one_setup_method(manifest, method)?;
    }
    Ok(())
}

fn validate_one_setup_method(
    manifest: &IntegrationProviderManifest,
    method: &SetupMethodDescriptor,
) -> Result<(), RegistryValidationError> {
    let id = &manifest.id;
    require_non_empty(id, "setup_methods.label", &method.label)?;
    require_non_empty(id, "setup_methods.attribution", &method.attribution)?;
    validate_setup_steps(id, &method.steps)?;
    validate_method_credential_compatibility(manifest, method.kind)?;
    let input_ids = validate_setup_inputs(id, method)?;
    validate_setup_permissions(id, method)?;
    validate_method_extras(manifest, method, &input_ids)
}

fn validate_setup_steps(id: &str, steps: &[String]) -> Result<(), RegistryValidationError> {
    check_field(
        id,
        steps.is_empty() || steps.len() > MAX_SETUP_STEPS,
        "setup_methods.steps",
        "must contain 1 to 5 plain-English steps",
    )?;
    for step in steps {
        require_non_empty(id, "setup_methods.steps", step)?;
    }
    Ok(())
}

fn validate_method_extras(
    manifest: &IntegrationProviderManifest,
    method: &SetupMethodDescriptor,
    input_ids: &BTreeSet<String>,
) -> Result<(), RegistryValidationError> {
    if let Some(note) = &method.expiry_note {
        require_non_empty(&manifest.id, "setup_methods.expiry_note", note)?;
    }
    if let Some(page) = &method.settings_page {
        require_non_empty(
            &manifest.id,
            "setup_methods.settings_page.label",
            &page.label,
        )?;
        validate_settings_url(manifest, method, &page.url_template, input_ids)?;
    }
    Ok(())
}

fn validate_method_credential_compatibility(
    manifest: &IntegrationProviderManifest,
    kind: SetupMethodKind,
) -> Result<(), RegistryValidationError> {
    let compatible = match kind {
        SetupMethodKind::VaultReference => manifest
            .credential_kinds
            .contains(&CredentialKind::VaultReference),
        SetupMethodKind::AppFlow => manifest
            .credential_kinds
            .contains(&CredentialKind::GithubAppInstallation),
        SetupMethodKind::Token => manifest.credential_kinds.iter().any(|cred| {
            matches!(
                cred,
                CredentialKind::FineGrainedPat
                    | CredentialKind::InternalIntegrationToken
                    | CredentialKind::BotToken
            )
        }),
    };
    check_field(
        &manifest.id,
        !compatible,
        "setup_methods.kind",
        "setup method does not match any declared credential_kinds",
    )
}

fn validate_setup_inputs(
    provider_id: &str,
    method: &SetupMethodDescriptor,
) -> Result<BTreeSet<String>, RegistryValidationError> {
    let mut ids = BTreeSet::new();
    for input in &method.inputs {
        check_field(
            provider_id,
            !is_valid_input_id(&input.id),
            "setup_methods.inputs.id",
            format!("invalid input identifier: {}", input.id),
        )?;
        require_non_empty(provider_id, "setup_methods.inputs.label", &input.label)?;
        check_field(
            provider_id,
            !ids.insert(input.id.clone()),
            "setup_methods.inputs.id",
            format!("duplicate input id: {}", input.id),
        )?;
    }
    Ok(ids)
}

fn is_valid_input_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 64
        && bytes[0].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-')
}

fn validate_setup_permissions(
    provider_id: &str,
    method: &SetupMethodDescriptor,
) -> Result<(), RegistryValidationError> {
    for perm in &method.permissions {
        for (field, val) in [
            ("setup_methods.permissions.name", &perm.name),
            ("setup_methods.permissions.level", &perm.level),
            ("setup_methods.permissions.reason", &perm.reason),
        ] {
            require_non_empty(provider_id, field, val)?;
        }
    }
    Ok(())
}

fn validate_settings_url(
    manifest: &IntegrationProviderManifest,
    method: &SetupMethodDescriptor,
    template: &str,
    input_ids: &BTreeSet<String>,
) -> Result<(), RegistryValidationError> {
    let rest = template.strip_prefix("https://").ok_or_else(|| {
        RegistryValidationError::invalid(
            &manifest.id,
            SETTINGS_URL_FIELD,
            "must start with https://",
        )
    })?;
    check_field(
        &manifest.id,
        rest.is_empty()
            || template
                .chars()
                .any(|ch| ch.is_control() || ch.is_whitespace()),
        SETTINGS_URL_FIELD,
        "must be a valid https URL without whitespace or control characters",
    )?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    check_field(
        &manifest.id,
        authority.contains('@') || authority.is_empty(),
        SETTINGS_URL_FIELD,
        "authority must be a plain host without userinfo",
    )?;
    validate_template_placeholders(&manifest.id, template, input_ids)?;
    validate_settings_host(manifest, method, authority)
}

fn validate_template_placeholders(
    provider_id: &str,
    template: &str,
    input_ids: &BTreeSet<String>,
) -> Result<(), RegistryValidationError> {
    let mut remainder = template;
    while let Some((before_open, after_open)) = remainder.split_once('{') {
        check_field(
            provider_id,
            before_open.contains('}'),
            SETTINGS_URL_FIELD,
            "unmatched closing placeholder brace",
        )?;
        let (name, after_close) = after_open.split_once('}').ok_or_else(|| {
            RegistryValidationError::invalid(
                provider_id,
                SETTINGS_URL_FIELD,
                "unclosed placeholder brace",
            )
        })?;
        check_field(
            provider_id,
            name.contains('{') || !input_ids.contains(name),
            SETTINGS_URL_FIELD,
            format!("unknown or malformed input placeholder {{{name}}}"),
        )?;
        remainder = after_close;
    }
    check_field(
        provider_id,
        remainder.contains('}'),
        SETTINGS_URL_FIELD,
        "unmatched closing placeholder brace",
    )
}

fn validate_settings_host(
    manifest: &IntegrationProviderManifest,
    method: &SetupMethodDescriptor,
    authority: &str,
) -> Result<(), RegistryValidationError> {
    let host = strip_optional_port(authority).ok_or_else(|| {
        RegistryValidationError::invalid(
            &manifest.id,
            SETTINGS_URL_FIELD,
            "authority has invalid TCP port",
        )
    })?;
    if let Some(var) = host.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
        let has_host_input = method
            .inputs
            .iter()
            .any(|input| input.id == var && input.kind == SetupInputKind::Host);
        let allowlists_host = manifest
            .host_allowlist_templates
            .iter()
            .any(|tpl| tpl == "{host}");
        return check_field(
            &manifest.id,
            !(manifest.host.mode == HostMode::Configurable && has_host_input && allowlists_host),
            SETTINGS_URL_FIELD,
            "templated host requires configurable mode, host input, and \"{host}\" allowlist entry",
        );
    }
    let allowed = host_matches_allowlist(
        host,
        &manifest.host_allowlist_templates,
        manifest.host.mode,
        manifest.host.default_host.as_deref(),
    );
    check_field(
        &manifest.id,
        !allowed,
        SETTINGS_URL_FIELD,
        format!("settings page host {host} is not in host_allowlist_templates"),
    )
}
