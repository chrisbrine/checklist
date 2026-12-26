//! Built-in metadata-only provider manifests for transactional write-back hooks (`CL-749`).

use std::collections::BTreeMap;

use checklist_integration_core::{
    ApiVersionPin, CredentialKind, DisplayNoun, HostMode, IntegrationProviderManifest,
    IntegrationProviderRegistry, NormalizedExternalState, ProviderActionDescriptor,
    ProviderCapabilities, ProviderCategory, ProviderHostConfig, ProviderPermission,
    REGISTRY_VERSION, RateLimitHints, SetupMethodDescriptor, SetupMethodKind,
};
use checklist_store_integrations::ExternalItemRecord;

struct ManifestSpec<'a> {
    id: &'a str,
    display_name: &'a str,
    category: ProviderCategory,
    noun: (&'a str, &'a str),
    host: ProviderHostConfig,
    allowlist: Vec<String>,
    capabilities: ProviderCapabilities,
    open_label: &'a str,
}

/// Build a validated metadata-only registry covering `github`, `sentry`, `gitea`, and any
/// additional provider IDs observed on `items` (preserving §1.1 extensibility for 4th providers).
pub(super) fn registry_for_items(items: &[ExternalItemRecord]) -> IntegrationProviderRegistry {
    try_build_registry(items).unwrap_or_else(|_| IntegrationProviderRegistry::builder().build())
}

fn try_build_registry(
    items: &[ExternalItemRecord],
) -> Result<IntegrationProviderRegistry, checklist_integration_core::RegistryValidationError> {
    let mut builder = IntegrationProviderRegistry::builder();
    for manifest in [github_manifest(), sentry_manifest(), gitea_manifest()] {
        builder = builder.register_manifest(manifest)?;
    }
    let mut seen: Vec<String> = ["github", "sentry", "gitea"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    for item in items {
        let pid = &item.identity.provider_id;
        let candidate = generic_manifest(pid);
        if seen.iter().all(|existing| existing != pid) && candidate.validate().is_ok() {
            seen.push(pid.clone());
            builder = builder.register_manifest(candidate)?;
        }
    }
    Ok(builder.build())
}

fn github_manifest() -> IntegrationProviderManifest {
    build_manifest(ManifestSpec {
        id: "github",
        display_name: "GitHub",
        category: ProviderCategory::CodeHost,
        noun: ("issue", "issues"),
        host: ProviderHostConfig {
            mode: HostMode::Fixed,
            default_host: Some("github.com".to_owned()),
        },
        allowlist: vec!["api.github.com".to_owned(), "github.com".to_owned()],
        capabilities: code_host_caps(true),
        open_label: "Open",
    })
}

fn gitea_manifest() -> IntegrationProviderManifest {
    build_manifest(ManifestSpec {
        id: "gitea",
        display_name: "Gitea",
        category: ProviderCategory::CodeHost,
        noun: ("issue", "issues"),
        host: ProviderHostConfig {
            mode: HostMode::Configurable,
            default_host: None,
        },
        allowlist: vec!["{host}".to_owned()],
        capabilities: code_host_caps(false),
        open_label: "Open",
    })
}

fn sentry_manifest() -> IntegrationProviderManifest {
    build_manifest(ManifestSpec {
        id: "sentry",
        display_name: "Sentry",
        category: ProviderCategory::ErrorMonitor,
        noun: ("error", "errors"),
        host: ProviderHostConfig {
            mode: HostMode::Fixed,
            default_host: Some("sentry.io".to_owned()),
        },
        allowlist: vec!["sentry.io".to_owned(), "*.sentry.io".to_owned()],
        capabilities: ProviderCapabilities {
            intake: true,
            full_fetch: true,
            attachments: true,
            comment: true,
            close: false,
            close_not_planned: false,
            reopen: false,
            resolve: true,
            resolve_in_commit: true,
            resolve_in_next_release: true,
            unresolve: true,
            counts: true,
            visibility: false,
            webhook_nudge: false,
            conditional_etag: false,
            cross_source_refs: true,
        },
        open_label: "Unresolved",
    })
}

fn generic_manifest(id: &str) -> IntegrationProviderManifest {
    build_manifest(ManifestSpec {
        id,
        display_name: id,
        category: ProviderCategory::IssueTracker,
        noun: ("item", "items"),
        host: ProviderHostConfig {
            mode: HostMode::Configurable,
            default_host: None,
        },
        allowlist: vec!["{host}".to_owned()],
        capabilities: code_host_caps(true),
        open_label: "Open",
    })
}

fn code_host_caps(close_not_planned: bool) -> ProviderCapabilities {
    ProviderCapabilities {
        intake: true,
        full_fetch: true,
        attachments: true,
        comment: true,
        close: true,
        close_not_planned,
        reopen: true,
        resolve: false,
        resolve_in_commit: false,
        resolve_in_next_release: false,
        unresolve: false,
        counts: false,
        visibility: true,
        webhook_nudge: !close_not_planned,
        conditional_etag: close_not_planned,
        cross_source_refs: true,
    }
}

fn build_manifest(spec: ManifestSpec<'_>) -> IntegrationProviderManifest {
    IntegrationProviderManifest {
        id: spec.id.to_owned(),
        registry_version: REGISTRY_VERSION,
        adapter_version: "1.0.0".to_owned(),
        enabled: true,
        display_name: spec.display_name.to_owned(),
        summary: "External issue tracker".to_owned(),
        category: spec.category,
        item_noun: DisplayNoun {
            singular: spec.noun.0.to_owned(),
            plural: spec.noun.1.to_owned(),
        },
        scope_noun: DisplayNoun {
            singular: "scope".to_owned(),
            plural: "scopes".to_owned(),
        },
        scope_placeholder: "owner/repo".to_owned(),
        default_triage_name: format!("{} {}", spec.display_name, spec.noun.1),
        host: spec.host,
        host_allowlist_templates: spec.allowlist,
        api_version_pin: ApiVersionPin {
            header_name: None,
            version_value: "v1".to_owned(),
        },
        credential_kinds: vec![
            CredentialKind::FineGrainedPat,
            CredentialKind::VaultReference,
        ],
        capabilities: spec.capabilities,
        setup_methods: vec![default_setup_method()],
        actions: vec![ProviderActionDescriptor {
            id: "close_on_done".to_owned(),
            label: "Close on Done".to_owned(),
            help: "Updates the external item when the ticket finishes.".to_owned(),
            default_enabled: true,
        }],
        state_labels: default_state_labels(spec.category, spec.open_label),
        rate_limit_hints: RateLimitHints {
            max_concurrent_requests: 2,
            default_page_size: 25,
            supports_etag: spec.capabilities.conditional_etag,
            respects_retry_after: true,
            reset_header: None,
        },
    }
}

fn default_setup_method() -> SetupMethodDescriptor {
    SetupMethodDescriptor {
        kind: SetupMethodKind::Token,
        label: "Token".to_owned(),
        attribution: "Comments appear under the configured integration account.".to_owned(),
        inputs: Vec::new(),
        steps: vec!["Configure token.".to_owned()],
        settings_page: None,
        permissions: vec![ProviderPermission {
            name: "Issues".to_owned(),
            level: "write".to_owned(),
            reason: "Update external items".to_owned(),
            required: true,
        }],
        expiry_note: None,
    }
}

fn default_state_labels(
    category: ProviderCategory,
    open_label: &str,
) -> BTreeMap<NormalizedExternalState, String> {
    let closed = if category == ProviderCategory::ErrorMonitor {
        "Resolved"
    } else {
        "Closed"
    };
    BTreeMap::from([
        (NormalizedExternalState::Open, open_label.to_owned()),
        (NormalizedExternalState::Closed, closed.to_owned()),
        (NormalizedExternalState::Resolved, "Resolved".to_owned()),
        (NormalizedExternalState::Ignored, "Ignored".to_owned()),
        (NormalizedExternalState::Unknown, "Unknown".to_owned()),
    ])
}
