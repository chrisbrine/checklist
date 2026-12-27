//! Built-in metadata-only provider manifests for transactional write-back hooks (`CL-749`).

use std::collections::BTreeMap;

use checklist_integration_core::{
    ApiVersionPin, CredentialKind, DisplayNoun, HostMode, IntegrationProviderManifest,
    IntegrationProviderRegistry, NormalizedExternalState, ProviderActionDescriptor,
    ProviderCapabilities, ProviderCategory, ProviderHostConfig, ProviderPermission,
    REGISTRY_VERSION, RateLimitHints, SetupMethodDescriptor, SetupMethodKind,
};
use checklist_store_integrations::{
    ExternalItemRecord, ProviderProjectionMeta, registered_provider_meta,
};

struct ManifestSpec<'a> {
    id: &'a str,
    display_name: &'a str,
    category: ProviderCategory,
    noun: (&'a str, &'a str),
    scope_noun: (&'a str, &'a str),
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
    let registered = registered_provider_meta();
    for item in items {
        let pid = &item.identity.provider_id;
        if seen.iter().any(|existing| existing == pid) {
            continue;
        }
        let candidate = registered
            .get(pid)
            .map(manifest_from_meta)
            .filter(|manifest| manifest.validate().is_ok())
            .unwrap_or_else(|| generic_manifest(pid));
        if candidate.validate().is_ok() {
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
        scope_noun: ("repository", "repositories"),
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
        scope_noun: ("repository", "repositories"),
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
        scope_noun: ("project", "projects"),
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

fn non_empty<'a>(value: &'a str, fallback: &'a str) -> &'a str {
    if value.trim().is_empty() { fallback } else { value }
}

fn parse_category(raw: &str) -> ProviderCategory {
    match raw {
        "code_host" => ProviderCategory::CodeHost,
        "error_monitor" => ProviderCategory::ErrorMonitor,
        "issue_tracker" => ProviderCategory::IssueTracker,
        _ => ProviderCategory::Other,
    }
}

fn meta_capabilities(meta: &ProviderProjectionMeta, category: ProviderCategory) -> ProviderCapabilities {
    let is_monitor = category == ProviderCategory::ErrorMonitor;
    ProviderCapabilities {
        intake: true, full_fetch: true, attachments: true, cross_source_refs: true,
        comment: meta.supports_comment, close: meta.supports_close,
        close_not_planned: meta.supports_close, reopen: meta.supports_reopen,
        resolve: meta.supports_resolve, resolve_in_commit: meta.supports_resolve,
        resolve_in_next_release: meta.supports_resolve,
        unresolve: meta.supports_resolve && meta.supports_reopen,
        counts: is_monitor, visibility: !is_monitor,
        webhook_nudge: false, conditional_etag: false,
    }
}

fn manifest_from_meta(meta: &ProviderProjectionMeta) -> IntegrationProviderManifest {
    let category = parse_category(&meta.category);
    let fixed = meta.host_mode == "fixed" && meta.default_host.is_some() && !meta.host_allowlist_templates.is_empty();
    let allowlist = if meta.host_allowlist_templates.is_empty() {
        vec!["{host}".to_owned()]
    } else {
        meta.host_allowlist_templates.clone()
    };
    build_manifest(ManifestSpec {
        id: &meta.id,
        display_name: non_empty(&meta.display_name, &meta.id),
        category,
        noun: (non_empty(&meta.item_singular, "item"), non_empty(&meta.item_plural, "items")),
        scope_noun: (non_empty(&meta.scope_singular, "scope"), non_empty(&meta.scope_plural, "scopes")),
        host: ProviderHostConfig {
            mode: if fixed { HostMode::Fixed } else { HostMode::Configurable },
            default_host: meta.default_host.clone(),
        },
        allowlist,
        capabilities: meta_capabilities(meta, category),
        open_label: if category == ProviderCategory::ErrorMonitor { "Unresolved" } else { "Open" },
    })
}

fn generic_manifest(id: &str) -> IntegrationProviderManifest {
    build_manifest(ManifestSpec {
        id,
        display_name: id,
        category: ProviderCategory::IssueTracker,
        noun: ("item", "items"),
        scope_noun: ("scope", "scopes"),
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
            singular: spec.scope_noun.0.to_owned(),
            plural: spec.scope_noun.1.to_owned(),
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::projection::project_external_item_cards;
    use checklist_integration_core::{ExternalItemRelation, ExternalVisibility};
    use checklist_store_integrations::{
        ExternalItemDisposition, ExternalItemIdentity, register_provider_projection_meta,
    };
    use time::OffsetDateTime;

    #[test]
    fn registered_fourth_error_monitor_projects_category_and_resolve_plan() {
        register_provider_projection_meta([ProviderProjectionMeta {
            id: "acme_errors".into(), display_name: "Acme Errors".into(),
            category: "error_monitor".into(), item_singular: "crash".into(),
            item_plural: "crashes".into(), scope_singular: "service".into(),
            scope_plural: "services".into(), host_mode: "fixed".into(),
            default_host: Some("errors.acme.test".into()),
            host_allowlist_templates: vec!["errors.acme.test".into()],
            supports_comment: true, supports_close: false,
            supports_reopen: false, supports_resolve: true,
        }]);
        let now = OffsetDateTime::now_utc();
        let item = ExternalItemRecord {
            id: "ext-acme-1".into(), project_id: "proj-1".into(), link_id: None,
            task_id: Some("task-1".into()), external_key: "ACME-404".into(),
            short_ref: "ACME-404".into(), url: "https://errors.acme.test/acme/mobile/404".into(),
            identity: ExternalItemIdentity {
                provider_id: "acme_errors".into(), host: "errors.acme.test".into(),
                external_scope: "acme/mobile".into(), external_id: "ERR-404".into(),
                regression_generation: 0,
            },
            relation_kind: ExternalItemRelation::Imported,
            disposition: ExternalItemDisposition::Imported,
            normalized_state: NormalizedExternalState::Open, state_label: String::new(),
            visibility: ExternalVisibility::Private, counts: None, first_retrieved_at: now,
            last_external_updated_at: None, observed_at: now, content_sha256: [0xaa; 32],
            snapshot_attachment_id: None, checklist_resolved_at: None,
            checklist_closed_by_action_id: None, latest_activity_summary: None,
            last_error_code: None, created_at: now, updated_at: now,
        };
        let registry = registry_for_items(std::slice::from_ref(&item));
        let cards = project_external_item_cards(&registry, &[item], &BTreeMap::new(), &[], true);
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].item.provider_name, "Acme Errors");
        assert_eq!(cards[0].item.category, ProviderCategory::ErrorMonitor);
        assert_eq!(cards[0].item.state_label, "Unresolved");
        let planned = cards[0].item.planned.as_ref().expect("open ticket plan");
        assert_eq!(planned.on_done_text, "Resolve crash with a note");
        assert_eq!(planned.on_cancel_text, "Post a comment");
    }
}
