//! Registry-driven provider projection metadata helpers (`CL-757` Finding #4).

use checklist_domain::protocol::dto::{ProviderProjectionMeta, register_provider_projection_meta};
use checklist_integration_core::{
    HostMode, IntegrationProviderManifest, IntegrationProviderRegistry, ProviderCategory,
};

fn provider_meta_from_manifest(manifest: &IntegrationProviderManifest) -> ProviderProjectionMeta {
    let category = match manifest.category {
        ProviderCategory::CodeHost => "code_host",
        ProviderCategory::ErrorMonitor => "error_monitor",
        ProviderCategory::IssueTracker => "issue_tracker",
        ProviderCategory::Other => "other",
    };
    let host_mode = match manifest.host.mode {
        HostMode::Fixed => "fixed",
        HostMode::Configurable => "configurable",
    };
    ProviderProjectionMeta {
        id: manifest.id.clone(),
        display_name: manifest.display_name.clone(),
        category: category.to_owned(),
        item_singular: manifest.item_noun.singular.clone(),
        item_plural: manifest.item_noun.plural.clone(),
        scope_singular: manifest.scope_noun.singular.clone(),
        scope_plural: manifest.scope_noun.plural.clone(),
        host_mode: host_mode.to_owned(),
        default_host: manifest.host.default_host.clone(),
        host_allowlist_templates: manifest.host_allowlist_templates.clone(),
        supports_comment: manifest.capabilities.comment,
        supports_close: manifest.capabilities.close,
        supports_reopen: manifest.capabilities.reopen,
        supports_resolve: manifest.capabilities.resolve,
    }
}

/// Publish every manifest in `registry` into the process-wide wire projection metadata map
/// so `checklist-store-tickets` and `checklist-store-project-access` enrich rows and facets
/// directly from the registry with zero hardcoded provider tables.
pub fn sync_provider_meta_registry(registry: &IntegrationProviderRegistry) {
    let entries: Vec<ProviderProjectionMeta> = registry
        .manifests()
        .into_iter()
        .map(provider_meta_from_manifest)
        .collect();
    register_provider_projection_meta(entries);
}
