//! Integration, fixture, webhook and CL-745 conformance tests for `checklist-integration-gitea`.

mod gitea_adapter {
    mod discovery;
    pub(crate) mod fixtures;
    mod hardening;
    pub(crate) mod intake_and_actions;
    pub(crate) mod mock_issues;
    pub(crate) mod mock_server;
    pub(crate) mod null_lists;
    pub(crate) mod webhook_nudge;
}

use std::collections::BTreeMap;
use std::sync::Arc;

use checklist_integration_core as core;
use checklist_integration_core::IssueSource as _;
use checklist_integration_core::conformance::{ConformanceScenario, ConformanceSuite};
use checklist_integration_gitea::{
    GITEA_API_VERSION_PIN, GITEA_PROVIDER_ID, GiteaClientConfig, GiteaIssueSource, gitea_manifest,
};
use time::OffsetDateTime;

use gitea_adapter::fixtures::{
    GITEA_HOST, PRIMARY_SCOPE_ID, RATE_LIMITED_SCOPE_ID, TOKEN_EXPIRED, TOKEN_MISSING_SCOPES,
    TOKEN_REJECTED, TOKEN_VALID,
};
use gitea_adapter::mock_server::spawn_mock_gitea;

#[test]
fn gitea_manifest_identity_and_host_validate() {
    let manifest = gitea_manifest();
    manifest
        .validate()
        .expect("Gitea manifest must pass registry validation");
    assert_eq!(manifest.id, GITEA_PROVIDER_ID);
    assert_eq!(manifest.registry_version, core::REGISTRY_VERSION);
    assert_eq!(manifest.category, core::ProviderCategory::CodeHost);
    assert_eq!(manifest.default_triage_name, "Gitea issues");
    assert_eq!(manifest.host.mode, core::HostMode::Configurable);
    assert_eq!(manifest.host.default_host, None);
    assert_eq!(manifest.host_allowlist_templates, vec!["{host}"]);
    assert_eq!(manifest.api_version_pin.header_name, None);
    assert_eq!(
        manifest.api_version_pin.version_value,
        GITEA_API_VERSION_PIN
    );
    assert!(manifest.host_allowed(GITEA_HOST, Some(GITEA_HOST)));
    assert!(!manifest.host_allowed("evil.example.com", Some(GITEA_HOST)));
}

#[test]
fn gitea_manifest_capabilities_and_setup_methods_match_contract() {
    use core::ProviderCapability as Cap;
    let manifest = gitea_manifest();
    let expected_enabled = [
        Cap::Intake,
        Cap::FullFetch,
        Cap::Attachments,
        Cap::Comment,
        Cap::Close,
        Cap::Reopen,
        Cap::Visibility,
        Cap::WebhookNudge,
        Cap::CrossSourceRefs,
    ];
    let expected_disabled = [
        Cap::CloseNotPlanned,
        Cap::Resolve,
        Cap::ResolveInCommit,
        Cap::ResolveInNextRelease,
        Cap::Unresolve,
        Cap::Counts,
        Cap::ConditionalEtag,
    ];
    assert!(
        expected_enabled
            .into_iter()
            .all(|c| manifest.capabilities.supports(c))
    );
    assert!(
        expected_disabled
            .into_iter()
            .all(|c| !manifest.capabilities.supports(c))
    );
    assert_eq!(manifest.setup_methods.len(), 2);
    assert_eq!(manifest.setup_methods[0].kind, core::SetupMethodKind::Token);
    assert_eq!(
        manifest.setup_methods[0]
            .settings_page
            .as_ref()
            .map(|p| p.url_template.as_str()),
        Some("https://{host}/user/settings/applications")
    );
    assert_eq!(
        manifest.setup_methods[1].kind,
        core::SetupMethodKind::VaultReference
    );
}

#[tokio::test]
async fn gitea_passes_full_cl745_conformance_suite() {
    let server = spawn_mock_gitea().await;
    let source = Arc::new(
        GiteaIssueSource::with_config(GiteaClientConfig {
            base_url_override: Some(server.origin.clone()),
            ..GiteaClientConfig::default()
        })
        .expect("construct GiteaIssueSource"),
    );
    let scenario = build_conformance_scenario();
    let report = ConformanceSuite::new(source)
        .run(&scenario)
        .await
        .expect("Gitea adapter must pass full CL-745 conformance suite");
    assert_eq!(report.provider_id, GITEA_PROVIDER_ID);
    assert_eq!(report.passed_checks.len(), 9);
}

#[test]
fn default_constructor_builds_valid_source() {
    let source = GiteaIssueSource::new().expect("default GiteaIssueSource::new");
    assert_eq!(source.manifest().id, GITEA_PROVIDER_ID);
}

fn gitea_cred(token: &str) -> core::ResolvedCredential {
    core::ResolvedCredential::new(core::CredentialKind::BotToken, token, GITEA_HOST)
}

fn gitea_scope(id: &str) -> core::ExternalScope {
    core::ExternalScope {
        canonical_id: id.to_owned(),
        display_name: id.to_owned(),
        visibility: core::ExternalVisibility::Private,
        host: GITEA_HOST.to_owned(),
        metadata: BTreeMap::new(),
    }
}

fn build_conformance_scenario() -> ConformanceScenario {
    let observed_at = OffsetDateTime::from_unix_timestamp(1_766_760_000).expect("timestamp");
    let cursor_ts = OffsetDateTime::from_unix_timestamp(1_766_700_000).expect("cursor timestamp");
    ConformanceScenario {
        ctx: core::EdgeRequestContext {
            correlation_id: "gitea-conformance-1".to_owned(),
            host: GITEA_HOST.to_owned(),
            observed_at,
            max_response_bytes: core::DEFAULT_MAX_RESPONSE_BYTES,
        },
        valid_credential: gitea_cred(TOKEN_VALID),
        rejected_credential: gitea_cred(TOKEN_REJECTED),
        expired_credential: gitea_cred(TOKEN_EXPIRED),
        missing_permissions_credential: gitea_cred(TOKEN_MISSING_SCOPES),
        expected_missing_permissions: vec!["read:repository".to_owned(), "write:issue".to_owned()],
        approval_pending_credential: None,
        installation_missing_credential: None,
        scope_query: Some("sudoku".to_owned()),
        expected_min_scopes: 2,
        primary_scope: gitea_scope(PRIMARY_SCOPE_ID),
        cursor_before_overlap: core::LinkCursorState {
            since_timestamp: Some(cursor_ts),
            opaque_cursor: None,
            etag: None,
        },
        expected_changed_ids: vec!["11".to_owned(), "12".to_owned()],
        excluded_pr_ids: vec!["13".to_owned()],
        etag_cursor: None,
        full_item_id: "11".to_owned(),
        missing_or_transferred_item_id: "99".to_owned(),
        rate_limited_scope: gitea_scope(RATE_LIMITED_SCOPE_ID),
        action_item_id: "15".to_owned(),
        action: core::ExternalAction {
            kind: core::ExternalActionKind::CloseCompleted,
            idempotency_marker: "gitea_action_marker_001".to_owned(),
            comment_body: "Fixed in commit abc1234.".to_owned(),
            commit_sha: Some("abc1234".to_owned()),
            resolve_preference: None,
        },
        oversized_item_id: "14".to_owned(),
        attachment_max_bytes: 512,
        mapping_config: core::LinkMappingConfig::default(),
    }
}
