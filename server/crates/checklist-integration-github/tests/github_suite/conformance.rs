//! Full `CL-745` reusable `ConformanceSuite` execution against `GitHubIssueSource`.

use std::collections::BTreeMap;
use std::sync::Arc;

use checklist_integration_core as core;
use checklist_integration_github::GitHubAppCredential;
use core::conformance::{ConformanceScenario, ConformanceSuite};
use core::manifest::CredentialKind;
use core::model::{
    ExternalAction, ExternalActionKind, ExternalScope, ExternalVisibility, LinkCursorState,
    LinkMappingConfig,
};
use core::source::{DEFAULT_MAX_RESPONSE_BYTES, EdgeRequestContext, ResolvedCredential};

use crate::fixtures;
use crate::server::{
    ETAG_SUDOKU, FakeGitHubServer, PAT_APPROVAL_PENDING, PAT_EXPIRED, PAT_MISSING_PERMS,
    PAT_REJECTED, PAT_VALID,
};

#[tokio::test]
async fn github_adapter_passes_full_cl745_conformance_suite() {
    let server = FakeGitHubServer::start().await;
    let source = Arc::new(server.source());
    let suite = ConformanceSuite::new(source);
    let scenario = build_pat_scenario();
    let report = suite
        .run(&scenario)
        .await
        .expect("GitHub adapter passes full CL-745 conformance suite");
    assert_eq!(report.provider_id, "github");
    assert_eq!(report.passed_checks.len(), 9);
    assert!(report.passed_checks.contains(&"credential_validation"));
    assert!(
        report
            .passed_checks
            .contains(&"changed_items_paging_overlap_etag_and_pr_exclusion")
    );
    assert!(
        report
            .passed_checks
            .contains(&"idempotent_action_and_restore_replay")
    );
    assert!(
        report
            .passed_checks
            .contains(&"oversized_fields_and_attachments")
    );
}

fn build_pat_scenario() -> ConformanceScenario {
    ConformanceScenario {
        ctx: EdgeRequestContext {
            correlation_id: "conformance-gh-pat".to_owned(),
            host: "api.github.com".to_owned(),
            observed_at: fixtures::fixed_time(1_798_280_000),
            max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
        },
        valid_credential: pat(PAT_VALID),
        rejected_credential: pat(PAT_REJECTED),
        expired_credential: pat(PAT_EXPIRED),
        missing_permissions_credential: pat(PAT_MISSING_PERMS),
        expected_missing_permissions: vec!["issues:write".to_owned(), "metadata:read".to_owned()],
        approval_pending_credential: Some(pat(PAT_APPROVAL_PENDING)),
        installation_missing_credential: Some(uninstalled_app_cred()),
        scope_query: Some("sudoku".to_owned()),
        expected_min_scopes: 3,
        primary_scope: gh_scope("acme/sudoku"),
        cursor_before_overlap: overlap_cursor(),
        expected_changed_ids: vec!["101".to_owned(), "103".to_owned(), "104".to_owned()],
        excluded_pr_ids: vec!["102".to_owned()],
        etag_cursor: Some(LinkCursorState {
            since_timestamp: None,
            opaque_cursor: None,
            etag: Some(ETAG_SUDOKU.to_owned()),
        }),
        full_item_id: "101".to_owned(),
        missing_or_transferred_item_id: "105".to_owned(),
        rate_limited_scope: gh_scope("acme/rate-limited"),
        action_item_id: "101".to_owned(),
        action: ExternalAction {
            kind: ExternalActionKind::CloseCompleted,
            idempotency_marker: "cl-action-752-001".to_owned(),
            comment_body: "Fixed in a1b2c3d.".to_owned(),
            commit_sha: Some("a1b2c3d".to_owned()),
            resolve_preference: None,
        },
        oversized_item_id: "104".to_owned(),
        attachment_max_bytes: 512,
        mapping_config: LinkMappingConfig::default(),
    }
}

fn uninstalled_app_cred() -> ResolvedCredential {
    let uninstalled_app = GitHubAppCredential {
        app_id: 778899,
        private_key_pem: fixtures::test_pkcs1_pem(),
        installation_id: Some(9999),
        app_slug: Some("checklist-app".to_owned()),
        account_login: None,
    };
    let secret = serde_json::to_string(&uninstalled_app).expect("serialize app");
    ResolvedCredential::new(
        CredentialKind::GithubAppInstallation,
        secret,
        "api.github.com",
    )
}

fn overlap_cursor() -> LinkCursorState {
    LinkCursorState {
        since_timestamp: Some(
            time::OffsetDateTime::parse(
                "2026-12-26T10:03:00Z",
                &time::format_description::well_known::Rfc3339,
            )
            .expect("ts"),
        ),
        opaque_cursor: None,
        etag: None,
    }
}

fn pat(secret: &str) -> ResolvedCredential {
    ResolvedCredential::new(CredentialKind::FineGrainedPat, secret, "api.github.com")
}

fn gh_scope(slug: &str) -> ExternalScope {
    ExternalScope {
        canonical_id: slug.to_owned(),
        display_name: slug.to_owned(),
        visibility: ExternalVisibility::Public,
        host: "github.com".to_owned(),
        metadata: BTreeMap::new(),
    }
}
