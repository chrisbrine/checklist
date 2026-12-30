//! Setup method, input, permission and settings URL template validation (§1.2).
use crate::error::RegistryValidationError;
use crate::manifest::host_rules::{host_matches_allowlist, strip_optional_port};
use crate::manifest::validate::{check_field, require_non_empty};
use crate::manifest::{
    CredentialKind, HostMode, IntegrationProviderManifest, SetupInputKind, SetupMethodDescriptor,
    SetupMethodKind,
};
use std::collections::BTreeSet;

const MAX_SETUP_STEPS: usize = 5;
const SETTINGS_URL_FIELD: &str = "setup_methods.settings_page.url_template";

pub(super) fn validate_setup_methods(
    m: &IntegrationProviderManifest,
) -> Result<(), RegistryValidationError> {
    check_field(
        &m.id,
        m.setup_methods.is_empty(),
        "setup_methods",
        "must not be empty",
    )?;
    let mut seen_kinds = BTreeSet::new();
    for method in &m.setup_methods {
        check_field(
            &m.id,
            !seen_kinds.insert(method.kind),
            "setup_methods",
            "duplicate setup method kind",
        )?;
        validate_one_setup_method(m, method)?;
    }
    Ok(())
}

fn validate_one_setup_method(
    m: &IntegrationProviderManifest,
    method: &SetupMethodDescriptor,
) -> Result<(), RegistryValidationError> {
    require_non_empty(&m.id, "setup_methods.label", &method.label)?;
    require_non_empty(&m.id, "setup_methods.attribution", &method.attribution)?;
    check_field(
        &m.id,
        method.steps.is_empty() || method.steps.len() > MAX_SETUP_STEPS,
        "setup_methods.steps",
        "must contain 1 to 5 plain-English steps",
    )?;
    for step in &method.steps {
        require_non_empty(&m.id, "setup_methods.steps", step)?;
    }
    validate_method_credential_compatibility(m, method.kind)?;
    let input_ids = validate_setup_inputs(&m.id, method)?;
    validate_setup_permissions(&m.id, method)?;
    validate_optional_setup_docs(m, method, &input_ids)
}

fn validate_optional_setup_docs(
    m: &IntegrationProviderManifest,
    method: &SetupMethodDescriptor,
    input_ids: &BTreeSet<String>,
) -> Result<(), RegistryValidationError> {
    if let Some(note) = &method.expiry_note {
        require_non_empty(&m.id, "setup_methods.expiry_note", note)?;
    }
    if let Some(page) = &method.settings_page {
        require_non_empty(&m.id, "setup_methods.settings_page.label", &page.label)?;
        validate_settings_url(m, method, &page.url_template, input_ids)?;
    }
    Ok(())
}

fn validate_method_credential_compatibility(
    m: &IntegrationProviderManifest,
    kind: SetupMethodKind,
) -> Result<(), RegistryValidationError> {
    let compatible = match kind {
        SetupMethodKind::VaultReference => {
            m.credential_kinds.contains(&CredentialKind::VaultReference)
        }
        SetupMethodKind::AppFlow => m
            .credential_kinds
            .contains(&CredentialKind::GithubAppInstallation),
        SetupMethodKind::Token => m.credential_kinds.iter().any(|c| {
            matches!(
                c,
                CredentialKind::FineGrainedPat
                    | CredentialKind::InternalIntegrationToken
                    | CredentialKind::BotToken
            )
        }),
    };
    check_field(
        &m.id,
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
        let b = input.id.as_bytes();
        let valid = !b.is_empty()
            && b.len() <= 64
            && b[0].is_ascii_alphanumeric()
            && b.iter()
                .all(|c| c.is_ascii_alphanumeric() || matches!(*c, b'_' | b'-'));
        check_field(
            provider_id,
            !valid,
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

fn validate_setup_permissions(
    provider_id: &str,
    method: &SetupMethodDescriptor,
) -> Result<(), RegistryValidationError> {
    for p in &method.permissions {
        for (f, v) in [
            ("setup_methods.permissions.name", &p.name),
            ("setup_methods.permissions.level", &p.level),
            ("setup_methods.permissions.reason", &p.reason),
        ] {
            require_non_empty(provider_id, f, v)?;
        }
    }
    Ok(())
}

fn url_err(id: &str, msg: impl Into<String>) -> RegistryValidationError {
    RegistryValidationError::invalid(id, SETTINGS_URL_FIELD, msg)
}

fn validate_settings_url(
    m: &IntegrationProviderManifest,
    method: &SetupMethodDescriptor,
    template: &str,
    input_ids: &BTreeSet<String>,
) -> Result<(), RegistryValidationError> {
    let rest = template
        .strip_prefix("https://")
        .ok_or_else(|| url_err(&m.id, "must start with https://"))?;
    let bad_chars = rest.is_empty()
        || template
            .chars()
            .any(|c| c.is_control() || c.is_whitespace());
    check_field(
        &m.id,
        bad_chars,
        SETTINGS_URL_FIELD,
        "must be a valid https URL without whitespace or control characters",
    )?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    check_field(
        &m.id,
        authority.contains('@') || authority.is_empty(),
        SETTINGS_URL_FIELD,
        "authority must be a plain host without userinfo",
    )?;
    validate_template_placeholders(&m.id, template, input_ids)?;
    validate_settings_host(m, method, authority)
}

fn validate_template_placeholders(
    provider_id: &str,
    mut remainder: &str,
    input_ids: &BTreeSet<String>,
) -> Result<(), RegistryValidationError> {
    while let Some((before, after)) = remainder.split_once('{') {
        check_field(
            provider_id,
            before.contains('}'),
            SETTINGS_URL_FIELD,
            "unmatched closing placeholder brace",
        )?;
        let (name, rest) = after
            .split_once('}')
            .ok_or_else(|| url_err(provider_id, "unclosed placeholder brace"))?;
        check_field(
            provider_id,
            name.contains('{') || !input_ids.contains(name),
            SETTINGS_URL_FIELD,
            format!("unknown or malformed input placeholder {{{name}}}"),
        )?;
        remainder = rest;
    }
    check_field(
        provider_id,
        remainder.contains('}'),
        SETTINGS_URL_FIELD,
        "unmatched closing placeholder brace",
    )
}

fn validate_settings_host(
    m: &IntegrationProviderManifest,
    method: &SetupMethodDescriptor,
    authority: &str,
) -> Result<(), RegistryValidationError> {
    let host = strip_optional_port(authority)
        .ok_or_else(|| url_err(&m.id, "authority has invalid TCP port"))?;
    if let Some(var) = host.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
        let has_host = method
            .inputs
            .iter()
            .any(|i| i.id == var && i.kind == SetupInputKind::Host);
        let allows = m.host_allowlist_templates.iter().any(|t| t == "{host}");
        return check_field(
            &m.id,
            !(m.host.mode == HostMode::Configurable && has_host && allows),
            SETTINGS_URL_FIELD,
            "templated host requires configurable mode, host input, and \"{host}\" allowlist entry",
        );
    }
    let allowed = host_matches_allowlist(
        host,
        &m.host_allowlist_templates,
        m.host.mode,
        m.host.default_host.as_deref(),
    );
    check_field(
        &m.id,
        !allowed,
        SETTINGS_URL_FIELD,
        format!("settings page host {host} is not in host_allowlist_templates"),
    )
}
