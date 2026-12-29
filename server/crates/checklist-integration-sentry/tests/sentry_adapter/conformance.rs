//! Reusable `CL-745` conformance suite run against `SentryIssueSource`.

use std::sync::{Arc, Mutex};

use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use checklist_integration_core::conformance::{ConformanceScenario, ConformanceSuite};
use checklist_integration_core::{
    CredentialKind, ExternalAction, ExternalActionKind, LinkCursorState, LinkMappingConfig,
    ResolvePreference, ResolvedCredential,
};
use checklist_integration_sentry::{SentryConfig, SentryIssueSource};

use crate::fixtures::{
    TOKEN_EXPIRED, TOKEN_MISSING_WRITE, TOKEN_REJECTED, base_ctx, primary_scope,
    rate_limited_scope, valid_cred,
};
use crate::server::{FakeSentryState, spawn_fake_sentry};

#[tokio::test]
async fn sentry_adapter_passes_full_conformance_suite() {
    let state = Arc::new(Mutex::new(FakeSentryState::new("https://us.sentry.io")));
    let base_url = spawn_fake_sentry(Arc::clone(&state)).await;
    let mut config = SentryConfig {
        api_base_url: Some(base_url.clone()),
        ..SentryConfig::default()
    };
    config
        .regional_base_urls
        .insert("us.sentry.io".to_owned(), base_url);
    let source = Arc::new(SentryIssueSource::with_config(config).expect("sentry source"));
    let report = ConformanceSuite::new(source)
        .run(&build_conformance_scenario())
        .await
        .expect("Sentry adapter must pass full CL-745 conformance suite");
    assert_eq!(report.provider_id, "sentry");
    assert_eq!(report.passed_checks.len(), 9);
}

fn build_conformance_scenario() -> ConformanceScenario {
    let since = OffsetDateTime::parse("2026-12-26T16:56:00Z", &Rfc3339).expect("valid ts");
    ConformanceScenario {
        ctx: base_ctx("sentry.io"),
        valid_credential: valid_cred(),
        rejected_credential: ResolvedCredential::new(
            CredentialKind::InternalIntegrationToken,
            TOKEN_REJECTED,
            "sentry.io",
        ),
        expired_credential: ResolvedCredential::new(
            CredentialKind::InternalIntegrationToken,
            TOKEN_EXPIRED,
            "sentry.io",
        ),
        missing_permissions_credential: ResolvedCredential::new(
            CredentialKind::InternalIntegrationToken,
            TOKEN_MISSING_WRITE,
            "sentry.io",
        ),
        expected_missing_permissions: vec!["Issue & Event: read & write".to_owned()],
        approval_pending_credential: None,
        installation_missing_credential: None,
        scope_query: Some("sudoku-ios".to_owned()),
        expected_min_scopes: 2,
        primary_scope: primary_scope("us.sentry.io"),
        cursor_before_overlap: LinkCursorState {
            since_timestamp: Some(since),
            opaque_cursor: None,
            etag: None,
        },
        expected_changed_ids: vec!["1001".to_owned(), "2001".to_owned(), "3001".to_owned()],
        excluded_pr_ids: Vec::new(),
        etag_cursor: None,
        full_item_id: "1001".to_owned(),
        missing_or_transferred_item_id: "999999".to_owned(),
        rate_limited_scope: rate_limited_scope("us.sentry.io"),
        action_item_id: "1001".to_owned(),
        action: ExternalAction {
            kind: ExternalActionKind::Resolve,
            idempotency_marker: "act-sentry-conformance-001".to_owned(),
            comment_body: "Fixed in abc1234.".to_owned(),
            commit_sha: Some("abc1234deadbeef".to_owned()),
            resolve_preference: Some(ResolvePreference::InCommit),
        },
        oversized_item_id: "2001".to_owned(),
        attachment_max_bytes: 1024,
        mapping_config: LinkMappingConfig::default(),
    }
}
