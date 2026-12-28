use super::*;
use crate::EgressConfig;
use checklist_integration_core::{
    ExternalActionKind, FakeIssueSource, IntegrationRefusalCode, REGISTRY_VERSION,
};

fn tracker_manifest() -> IntegrationProviderManifest {
    let mut manifest = gitea_manifest();
    manifest.id = "example_tracker".into();
    manifest.display_name = "Example Tracker".into();
    manifest.capabilities.close = false;
    manifest.capabilities.reopen = false;
    manifest.capabilities.webhook_nudge = false;
    manifest
}

const TRACKER: ProviderPlugin = ProviderPlugin {
    manifest: tracker_manifest,
    source: |_| Arc::new(FakeIssueSource::new(tracker_manifest(), Default::default())),
};

fn assert_parity(metadata: &IntegrationProviderRegistry, sources: &IntegrationProviderRegistry) {
    assert_eq!(metadata.registry_version(), REGISTRY_VERSION);
    assert_eq!(metadata.manifests(), sources.manifests());
    for manifest in metadata.manifests() {
        assert!(metadata.operational_source(&manifest.id).is_err());
        let adapter = sources.operational_source(&manifest.id);
        if manifest.enabled {
            assert_eq!(adapter.unwrap().manifest(), manifest);
        } else {
            assert!(adapter.is_err());
        }
    }
}

#[test]
fn compiled_manifests_match_every_edge_adapter() {
    let egress = EgressHttpClient::new(EgressConfig::default()).unwrap();
    let sources = edge_provider_registry(&egress, None).unwrap();
    assert_parity(&shared_provider_registry(), &sources);
}

#[test]
fn one_extra_entry_registers_metadata_and_dispatch_with_its_own_capabilities() {
    let mut plugins = PROVIDERS.to_vec();
    plugins.push(TRACKER);
    let egress = EgressHttpClient::new(EgressConfig::default()).unwrap();
    let metadata = metadata_registry(&plugins).unwrap();
    let sources = source_registry(&plugins, &egress, None).unwrap();
    assert_parity(&metadata, &sources);
    assert_eq!(metadata.manifests().len(), PROVIDERS.len() + 1);
    for registry in [&metadata, &sources] {
        let id = "example_tracker";
        assert!(
            registry
                .require_action_supported(id, ExternalActionKind::Comment)
                .is_ok()
        );
        assert_eq!(
            registry
                .require_action_supported(id, ExternalActionKind::CloseCompleted)
                .unwrap_err(),
            IntegrationRefusalCode::IntegrationActionUnsupported
        );
    }
}

#[test]
fn disabled_entry_is_readable_but_cannot_dispatch() {
    fn disabled() -> IntegrationProviderManifest {
        IntegrationProviderManifest {
            enabled: false,
            ..tracker_manifest()
        }
    }
    let plugins = [ProviderPlugin {
        manifest: disabled,
        source: |_| Arc::new(FakeIssueSource::new(disabled(), Default::default())),
    }];
    let egress = EgressHttpClient::new(EgressConfig::default()).unwrap();
    let metadata = metadata_registry(&plugins).unwrap();
    let sources = source_registry(&plugins, &egress, None).unwrap();
    for registry in [&metadata, &sources] {
        let id = "example_tracker";
        assert!(!registry.manifest(id).unwrap().enabled);
        assert_eq!(
            registry.require_enabled(id).unwrap_err(),
            IntegrationRefusalCode::IntegrationProviderDisabled
        );
        assert!(registry.operational_source(id).is_err());
    }
}

#[test]
fn duplicate_ids_and_mismatched_factories_fail_before_publication() {
    let egress = EgressHttpClient::new(EgressConfig::default()).unwrap();
    let duplicates = [TRACKER, TRACKER];
    assert!(metadata_registry(&duplicates).is_err());
    assert!(source_registry(&duplicates, &egress, None).is_err());
    let drift = ProviderPlugin {
        manifest: tracker_manifest,
        source: |_| {
            let mut manifest = tracker_manifest();
            manifest.capabilities.comment = false;
            Arc::new(FakeIssueSource::new(manifest, Default::default()))
        },
    };
    assert!(source_registry(&[drift], &egress, None).is_err());
}
