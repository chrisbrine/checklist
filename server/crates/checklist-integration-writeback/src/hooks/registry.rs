//! Transactional hooks may plan only from compiled manifests.

use super::shared_provider_registry;
use crate::{WriteBackConfig, build_planned_actions};
use checklist_integration_core::{ExternalActionKind, IntegrationRefusalCode};
use checklist_store_integrations::{ProviderProjectionMeta, register_provider_projection_meta};

#[test]
fn projection_metadata_cannot_grant_write_access_to_an_unknown_provider() {
    register_provider_projection_meta([ProviderProjectionMeta {
        id: "acme_errors".into(),
        display_name: "Acme Errors".into(),
        category: "error_monitor".into(),
        item_singular: "crash".into(),
        item_plural: "crashes".into(),
        scope_singular: "service".into(),
        scope_plural: "services".into(),
        host_mode: "fixed".into(),
        default_host: Some("errors.acme.test".into()),
        host_allowlist_templates: vec!["errors.acme.test".into()],
        supports_comment: true,
        supports_close: false,
        supports_reopen: false,
        supports_resolve: true,
    }]);

    let registry = shared_provider_registry();
    assert_eq!(
        registry
            .require_action_supported("acme_errors", ExternalActionKind::Resolve)
            .unwrap_err(),
        IntegrationRefusalCode::IntegrationProviderUnknown
    );
}

#[test]
fn hooks_plan_from_real_adapter_capabilities_without_operational_sources() {
    let registry = shared_provider_registry();
    let mut config = WriteBackConfig::default();
    config.close_on_cancel = true;
    for (id, done, cancel) in [
        (
            "github",
            "Close issue as completed with a comment",
            "Close issue as not planned with a comment",
        ),
        (
            "gitea",
            "Close issue as completed with a comment",
            "Close issue with a comment",
        ),
        ("sentry", "Resolve error with a note", "Post a comment"),
    ] {
        let manifest = registry.require_enabled(id).unwrap();
        assert!(registry.operational_source(id).is_err());
        let plan = build_planned_actions(manifest, &config);
        assert_eq!(plan.on_done_text, done);
        assert_eq!(plan.on_cancel_text, cancel);
    }
}

#[test]
fn limited_provider_never_promises_unavailable_writes() {
    let registry = shared_provider_registry();
    let mut tracker = registry.manifest("gitea").unwrap().clone();
    tracker.id = "example_tracker".into();
    tracker.capabilities.close = false;
    tracker.capabilities.reopen = false;
    tracker.validate().unwrap();
    let config = WriteBackConfig::default();
    let plan = build_planned_actions(&tracker, &config);
    assert_eq!(plan.on_done_text, "Post a comment");
    assert_eq!(plan.on_cancel_text, "Post a comment");

    tracker.capabilities.comment = false;
    tracker.validate().unwrap();
    let plan = build_planned_actions(&tracker, &config);
    assert_eq!(plan.on_done_text, "Leave issue unchanged");
    assert_eq!(plan.on_cancel_text, "Leave issue unchanged");
}
