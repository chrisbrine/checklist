//! Setup method, input, permission and settings URL template validation (§1.2).

use std::collections::BTreeSet;

use crate::error::RegistryValidationError;
use crate::manifest::host_rules::{host_matches_allowlist, strip_optional_port};
use crate::manifest::validate::require_non_empty;
use crate::manifest::{
    CredentialKind, HostMode, IntegrationProviderManifest, SetupInputKind, SetupMethodDescriptor,
    SetupMethodKind,
};

const MAX_SETUP_STEPS: usize = 5;

pub(super) fn validate_setup_methods(
    manifest: &IntegrationProviderManifest,
) -> Result<(), RegistryValidationError> {
    if manifest.setup_methods.is_empty() {
        return Err(RegistryValidationError::invalid(
            &manifest.id,
            "setup_methods",
            "must not be empty",
        ));
    }
    let mut seen_kinds = BTreeSet::new();
    for method in &manifest.setup_methods {
        if !seen_kinds.insert(method.kind) {
            return Err(RegistryValidationError::invalid(
                &manifest.id,
                "setup_methods",
                "duplicate setup method kind",
            ));
        }
        validate_one_setup_method(manifest, method)?;
    }
    Ok(())
}

fn validate_one_setup_method(
    manifest: &IntegrationProviderManifest,
    method: &SetupMethodDescriptor,
) -> Result<(), RegistryValidationError> {
    require_non_empty(&manifest.id, "setup_methods.label", &method.label)?;
    require_non_empty(
        &manifest.id,
        "setup_methods.attribution",
        &method.attribution,
    )?;
    validate_setup_steps(&manifest.id, &method.steps)?;
    validate_method_credential_compatibility(manifest, method.kind)?;
    let input_ids = validate_setup_inputs(&manifest.id, method)?;
    validate_setup_permissions(&manifest.id, method)?;
    validate_optional_settings_page(manifest, method, &input_ids)
}

fn validate_setup_steps(
    provider_id: &str,
    steps: &[String],
) -> Result<(), RegistryValidationError> {
    if steps.is_empty() || steps.len() > MAX_SETUP_STEPS {
        return Err(RegistryValidationError::invalid(
            provider_id,
            "setup_methods.steps",
            "must contain 1 to 5 plain-English steps",
        ));
    }
    for step in steps {
        require_non_empty(provider_id, "setup_methods.steps", step)?;
    }
    Ok(())
}

fn validate_optional_settings_page(
    manifest: &IntegrationProviderManifest,
    method: &SetupMethodDescriptor,
    input_ids: &BTreeSet<String>,
) -> Result<(), RegistryValidationError> {
    let Some(page) = &method.settings_page else {
        return Ok(());
    };
    require_non_empty(
        &manifest.id,
        "setup_methods.settings_page.label",
        &page.label,
    )?;
    validate_settings_url(manifest, method, &page.url_template, input_ids)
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
    if !compatible {
        return Err(RegistryValidationError::invalid(
            &manifest.id,
            "setup_methods.kind",
            "setup method does not match any declared credential_kinds",
        ));
    }
    Ok(())
}

fn validate_setup_inputs(
    provider_id: &str,
    method: &SetupMethodDescriptor,
) -> Result<BTreeSet<String>, RegistryValidationError> {
    let mut ids = BTreeSet::new();
    for input in &method.inputs {
        require_non_empty(provider_id, "setup_methods.inputs.id", &input.id)?;
        require_non_empty(provider_id, "setup_methods.inputs.label", &input.label)?;
        if !ids.insert(input.id.clone()) {
            return Err(RegistryValidationError::invalid(
                provider_id,
                "setup_methods.inputs.id",
                format!("duplicate input id: {}", input.id),
            ));
        }
    }
    Ok(ids)
}

fn validate_setup_permissions(
    provider_id: &str,
    method: &SetupMethodDescriptor,
) -> Result<(), RegistryValidationError> {
    for perm in &method.permissions {
        require_non_empty(provider_id, "setup_methods.permissions.name", &perm.name)?;
        require_non_empty(provider_id, "setup_methods.permissions.level", &perm.level)?;
        require_non_empty(
            provider_id,
            "setup_methods.permissions.reason",
            &perm.reason,
        )?;
    }
    Ok(())
}

fn validate_settings_url(
    manifest: &IntegrationProviderManifest,
    method: &SetupMethodDescriptor,
    template: &str,
    input_ids: &BTreeSet<String>,
) -> Result<(), RegistryValidationError> {
    let Some(rest) = template.strip_prefix("https://") else {
        return Err(RegistryValidationError::invalid(
            &manifest.id,
            "setup_methods.settings_page.url_template",
            "must start with https://",
        ));
    };
    if rest.is_empty()
        || template
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return Err(RegistryValidationError::invalid(
            &manifest.id,
            "setup_methods.settings_page.url_template",
            "must be a valid https URL without whitespace or control characters",
        ));
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.contains('@') || authority.is_empty() {
        return Err(RegistryValidationError::invalid(
            &manifest.id,
            "setup_methods.settings_page.url_template",
            "authority must be a plain host without userinfo",
        ));
    }
    validate_template_placeholders(&manifest.id, template, input_ids)?;
    validate_settings_host(manifest, method, authority)
}

fn validate_template_placeholders(
    provider_id: &str,
    template: &str,
    input_ids: &BTreeSet<String>,
) -> Result<(), RegistryValidationError> {
    let mut remainder = template;
    while let Some((_, after_open)) = remainder.split_once('{') {
        let Some((name, after_close)) = after_open.split_once('}') else {
            return Err(RegistryValidationError::invalid(
                provider_id,
                "setup_methods.settings_page.url_template",
                "unclosed placeholder brace",
            ));
        };
        if !input_ids.contains(name) {
            return Err(RegistryValidationError::invalid(
                provider_id,
                "setup_methods.settings_page.url_template",
                format!("unknown input placeholder {{{name}}}"),
            ));
        }
        remainder = after_close;
    }
    Ok(())
}

fn validate_settings_host(
    manifest: &IntegrationProviderManifest,
    method: &SetupMethodDescriptor,
    authority: &str,
) -> Result<(), RegistryValidationError> {
    if let Some(var) = authority
        .strip_prefix('{')
        .and_then(|s| s.strip_suffix('}'))
    {
        let has_host_input = method
            .inputs
            .iter()
            .any(|input| input.id == var && input.kind == SetupInputKind::Host);
        if manifest.host.mode == HostMode::Configurable && has_host_input {
            return Ok(());
        }
        return Err(RegistryValidationError::invalid(
            &manifest.id,
            "setup_methods.settings_page.url_template",
            "templated host requires configurable host mode and matching host input",
        ));
    }
    let host = strip_optional_port(authority);
    if !host_matches_allowlist(
        host,
        &manifest.host_allowlist_templates,
        manifest.host.mode,
        manifest.host.default_host.as_deref(),
    ) {
        return Err(RegistryValidationError::invalid(
            &manifest.id,
            "setup_methods.settings_page.url_template",
            format!("settings page host {host} is not in host_allowlist_templates"),
        ));
    }
    Ok(())
}
