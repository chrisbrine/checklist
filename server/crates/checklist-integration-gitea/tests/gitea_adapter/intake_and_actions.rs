//! Dedicated Gitea intake, mapping, attachment and idempotent action tests.

use std::collections::BTreeMap;

use checklist_integration_core::{
    ActionAppliedVia, ActionReceiptState, AttachmentDownloadRequest, BoundedMemorySink,
    ChangedItemsRequest, CredentialKind, DEFAULT_MAX_RESPONSE_BYTES, EdgeRequestContext,
    ExternalAction, ExternalActionKind, ExternalAttachmentRef, ExternalScope, ExternalVisibility,
    IntegrationReasonCode, IssueSource, LinkCursorState, LinkFilterConfig, LinkMappingConfig,
    ResolvedCredential, SourceError, TicketKind, TicketPriority,
};
use checklist_integration_gitea::{GiteaClientConfig, GiteaIssueSource};
use time::OffsetDateTime;

use crate::gitea_adapter::fixtures::{GITEA_HOST, PRIMARY_SCOPE_ID, TOKEN_VALID};
use crate::gitea_adapter::mock_server::spawn_mock_gitea;

pub(crate) fn test_ctx() -> EdgeRequestContext {
    EdgeRequestContext {
        correlation_id: "gitea-test".to_owned(),
        host: GITEA_HOST.to_owned(),
        observed_at: OffsetDateTime::from_unix_timestamp(1_766_760_000).expect("ts"),
        max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
    }
}

pub(crate) fn valid_cred() -> ResolvedCredential {
    ResolvedCredential::new(CredentialKind::BotToken, TOKEN_VALID, GITEA_HOST)
}

pub(crate) fn primary_scope() -> ExternalScope {
    ExternalScope {
        canonical_id: PRIMARY_SCOPE_ID.to_owned(),
        display_name: PRIMARY_SCOPE_ID.to_owned(),
        visibility: ExternalVisibility::Private,
        host: GITEA_HOST.to_owned(),
        metadata: BTreeMap::new(),
    }
}

pub(crate) fn mock_source(origin: &str) -> GiteaIssueSource {
    GiteaIssueSource::with_config(GiteaClientConfig {
        base_url_override: Some(origin.to_owned()),
        ..GiteaClientConfig::default()
    })
    .expect("construct GiteaIssueSource")
}

#[tokio::test]
async fn intake_sets_type_issues_and_defensively_excludes_pull_requests() {
    let server = spawn_mock_gitea().await;
    server
        .state
        .lock()
        .expect("lock")
        .inject_pr_even_when_issues_requested = true;
    let source = mock_source(&server.origin);
    let page = source
        .list_changed_items(
            &test_ctx(),
            &valid_cred(),
            ChangedItemsRequest {
                scope: &primary_scope(),
                cursor: &LinkCursorState::default(),
                filters: &LinkFilterConfig::default(),
                limit: 50,
            },
        )
        .await
        .expect("list_changed_items");
    let ids: Vec<&str> = page.items.iter().map(|i| i.external_id.as_str()).collect();
    assert!(ids.contains(&"11"));
    assert!(ids.contains(&"12"));
    assert!(!ids.contains(&"13"), "PR #13 must be excluded");

    let queries = server
        .state
        .lock()
        .expect("lock")
        .recorded_issue_queries
        .clone();
    assert_eq!(
        queries[0].get("type").map(String::as_str),
        Some("issues"),
        "list_changed_items must request type=issues"
    );

    let pr_err = source
        .fetch_item_full(&test_ctx(), &valid_cred(), &primary_scope(), "13")
        .await
        .expect_err("fetching PR #13 must fail as deleted/transferred");
    assert_eq!(
        pr_err.reason_code(),
        Some(IntegrationReasonCode::ItemDeletedOrTransferred)
    );
}

#[tokio::test]
async fn fetch_full_captures_all_gitea_metadata_and_maps_draft_fields() {
    let server = spawn_mock_gitea().await;
    let source = mock_source(&server.origin);
    let item = source
        .fetch_item_full(&test_ctx(), &valid_cred(), &primary_scope(), "11")
        .await
        .expect("fetch issue #11");
    assert_eq!(item.external_key, "chris/sudoku#11");
    assert_eq!(item.author.handle, "chris");
    assert_eq!(item.assignees.len(), 1);
    assert_eq!(item.assignees[0].handle, "alex");
    assert_eq!(item.milestone.as_deref(), Some("v2.1"));
    assert_eq!(item.labels, vec!["bug", "priority:high"]);
    assert_eq!(item.comments.len(), 1);
    assert_eq!(item.timeline_refs.len(), 2);
    assert!(
        item.attachments
            .iter()
            .any(|a| a.filename == "crash.log"
                && a.external_attachment_id.as_deref() == Some("7001"))
    );
    assert!(item.attachments.iter().any(|a| a.filename == "small.png"));
    assert!(item.raw_payloads.contains_key("issue"));
    assert!(item.raw_payloads.contains_key("comments"));
    assert!(item.raw_payloads.contains_key("timeline"));
    assert!(item.raw_payloads.contains_key("assets"));

    let mapped = source.map_item_to_draft(&item, &LinkMappingConfig::default());
    assert_eq!(mapped.kind, TicketKind::Bug);
    assert_eq!(mapped.priority, TicketPriority::High);
    assert_eq!(mapped.tags, vec!["source:gitea"]);
    assert_eq!(
        mapped.starter_fields.platform.as_deref(),
        Some("macOS 15.2")
    );
    assert_eq!(mapped.starter_fields.build.as_deref(), Some("2.1.0-rc1"));
    assert!(mapped.starter_fields.reproduction.is_some());
    assert!(mapped.starter_fields.expected.is_some());
    assert!(mapped.starter_fields.actual.is_some());

    let auth_headers = server
        .state
        .lock()
        .expect("lock")
        .recorded_auth_headers
        .clone();
    assert!(
        auth_headers
            .iter()
            .all(|h| h == &format!("token {TOKEN_VALID}"))
    );
}

#[tokio::test]
async fn optional_timeline_and_assets_404_do_not_fail_full_fetch() {
    let server = spawn_mock_gitea().await;
    server
        .state
        .lock()
        .expect("lock")
        .disable_timeline_and_assets = true;
    let source = mock_source(&server.origin);
    let item = source
        .fetch_item_full(&test_ctx(), &valid_cred(), &primary_scope(), "11")
        .await
        .expect("full fetch should degrade gracefully when timeline/assets 404");
    assert!(item.timeline_refs.is_empty());
    assert_eq!(item.comments.len(), 1);
    assert!(item.attachments.iter().any(|a| a.filename == "small.png"));

    let transferred = source
        .fetch_item_full(&test_ctx(), &valid_cred(), &primary_scope(), "98")
        .await
        .expect_err("transferred issue must report item_deleted_or_transferred");
    assert_eq!(
        transferred.reason_code(),
        Some(IntegrationReasonCode::ItemDeletedOrTransferred)
    );
}

fn make_action(kind: ExternalActionKind, marker: &str, body: &str) -> ExternalAction {
    ExternalAction {
        kind,
        idempotency_marker: marker.to_owned(),
        comment_body: body.to_owned(),
        commit_sha: None,
        resolve_preference: None,
    }
}

#[tokio::test]
async fn unsupported_actions_are_rejected() {
    let server = spawn_mock_gitea().await;
    let source = mock_source(&server.origin);
    let (ctx, cred, scope) = (test_ctx(), valid_cred(), primary_scope());
    for unsupported in [
        ExternalActionKind::CloseNotPlanned,
        ExternalActionKind::Resolve,
        ExternalActionKind::Unresolve,
    ] {
        let action = make_action(unsupported, "unsupported_marker", "Done.");
        let err = source
            .apply_action(&ctx, &cred, &scope, "15", &action)
            .await
            .expect_err("unsupported action must fail");
        assert!(matches!(err, SourceError::ActionUnsupported(_)));
    }
}

#[tokio::test]
async fn actions_comment_close_reopen_are_idempotent() {
    let server = spawn_mock_gitea().await;
    let source = mock_source(&server.origin);
    let (ctx, cred, scope) = (test_ctx(), valid_cred(), primary_scope());

    let comment = make_action(ExternalActionKind::Comment, "comment_m15", "Investigating.");
    let c1 = source
        .apply_action(&ctx, &cred, &scope, "15", &comment)
        .await
        .expect("post comment");
    assert_eq!(c1.applied_via, Some(ActionAppliedVia::Executed));
    let c2 = source
        .apply_action(&ctx, &cred, &scope, "15", &comment)
        .await
        .expect("replay comment");
    assert_eq!(c2.applied_via, Some(ActionAppliedVia::AlreadyAppliedMarker));

    let close = make_action(
        ExternalActionKind::CloseCompleted,
        "close_m15",
        "Fixed in commit 1234abc.",
    );
    let cl1 = source
        .apply_action(&ctx, &cred, &scope, "15", &close)
        .await
        .expect("close issue");
    assert_eq!(cl1.applied_via, Some(ActionAppliedVia::Executed));
    let cl2 = source
        .apply_action(&ctx, &cred, &scope, "15", &close)
        .await
        .expect("replay close");
    assert_eq!(
        cl2.applied_via,
        Some(ActionAppliedVia::AlreadyAppliedMarker)
    );

    let reopen = make_action(ExternalActionKind::Reopen, "reopen_m15", "Reopened.");
    let ro = source
        .apply_action(&ctx, &cred, &scope, "15", &reopen)
        .await
        .expect("reopen issue");
    assert_eq!(ro.applied_via, Some(ActionAppliedVia::Executed));

    let gone = source
        .apply_action(&ctx, &cred, &scope, "99", &reopen)
        .await
        .expect("missing issue yields skipped receipt");
    assert_eq!(gone.state, ActionReceiptState::Skipped);
    assert_eq!(gone.applied_via, Some(ActionAppliedVia::ItemGone));

    let guard = server.state.lock().expect("lock");
    assert_eq!(guard.comment_post_count, 3, "replays must not double-post");
    assert_eq!(
        guard.state_patch_count, 2,
        "close + reopen state transitions"
    );
}

fn attachment_ref(filename: &str, path: &str) -> ExternalAttachmentRef {
    ExternalAttachmentRef {
        external_attachment_id: None,
        filename: filename.to_owned(),
        media_type: None,
        declared_bytes: None,
        download_url: format!("https://{GITEA_HOST}{path}"),
        requires_provider_auth: true,
        skip_reason: None,
    }
}

#[tokio::test]
async fn attachment_redirects_and_custom_client_enforce_host_allowlist() {
    let server = spawn_mock_gitea().await;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("client");
    let source = GiteaIssueSource::with_client(
        GiteaClientConfig {
            base_url_override: Some(server.origin.clone()),
            ..GiteaClientConfig::default()
        },
        client,
    );
    let ok_ref = attachment_ref("small.png", "/attachments/redirect-ok");
    let mut sink = BoundedMemorySink::new("small.png", 512);
    let dl = source
        .download_attachment(
            &test_ctx(),
            &valid_cred(),
            AttachmentDownloadRequest {
                scope: &primary_scope(),
                attachment: &ok_ref,
                max_bytes: 512,
            },
            &mut sink,
        )
        .await
        .expect("same-host redirect should succeed");
    assert!(dl.bytes_written > 0 && dl.sha256_hex.is_some());

    let evil_ref = attachment_ref("leak.bin", "/attachments/redirect-evil");
    let mut evil_sink = BoundedMemorySink::new("leak.bin", 512);
    let err = source
        .download_attachment(
            &test_ctx(),
            &valid_cred(),
            AttachmentDownloadRequest {
                scope: &primary_scope(),
                attachment: &evil_ref,
                max_bytes: 512,
            },
            &mut evil_sink,
        )
        .await
        .expect_err("redirect to non-allowlisted host must fail");
    assert_eq!(
        err.reason_code(),
        Some(IntegrationReasonCode::AttachmentHostDisallowed)
    );
}

#[tokio::test]
async fn gitea_28_omitted_oauth_scopes_header_and_403_required_scopes_are_classified_cleanly() {
    let server = spawn_mock_gitea().await;
    server.state.lock().expect("lock").omit_oauth_scopes = true;
    let source = mock_source(&server.origin);

    // 1. Valid Gitea 28.4.0 token without x-oauth-scopes succeeds without fabricating write:issue.
    let acct = source
        .validate_credential(&test_ctx(), &valid_cred())
        .await
        .expect("omitted x-oauth-scopes must not reject valid token");
    assert_eq!(acct.account_display, "@checklist-bot");
    assert_eq!(acct.granted_scopes, vec!["read:repository", "read:issue"]);
    assert!(!acct.granted_scopes.iter().any(|s| s == "write:issue"));
    assert!(acct.permission_summary.contains("omitted x-oauth-scopes"));

    // 2. Token lacking read:issue fails early with PermissionMissing(["write:issue"]), not read:repository!
    server.state.lock().expect("lock").reject_issue_search_scope = true;
    let err = source
        .validate_credential(&test_ctx(), &valid_cred())
        .await
        .expect_err("missing issue scope should fail");
    match err {
        SourceError::PermissionMissing {
            missing_permissions,
            ..
        } => assert_eq!(missing_permissions, vec!["write:issue"]),
        other => panic!("expected PermissionMissing, got {other:?}"),
    }

    // 3. Write-back 403 `required=[write:issue], token scope=...,read:repository,...`
    //    surfaces PermissionMissing(["write:issue"]) ONLY (never granted scopes!).
    server
        .state
        .lock()
        .expect("lock")
        .reject_comment_write_scope = true;
    let wb_err = source
        .apply_action(
            &test_ctx(),
            &valid_cred(),
            &primary_scope(),
            "15",
            &make_action(ExternalActionKind::Comment, "marker-scope-403", "Fixed."),
        )
        .await
        .expect_err("write-back missing write:issue must return PermissionMissing");
    assert_eq!(
        wb_err.reason_code(),
        Some(IntegrationReasonCode::PermissionMissing)
    );
    assert_eq!(wb_err.missing_permissions(), &["write:issue".to_owned()]);
}
