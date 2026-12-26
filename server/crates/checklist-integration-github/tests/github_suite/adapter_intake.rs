//! Full fetch, attachment redirects, issue-form/label mapping, actions and rate-limit tests.

use std::collections::BTreeMap;

use checklist_integration_core::{
    ActionAppliedVia, ActionReceiptState, AttachmentDownloadRequest, BoundedMemorySink,
    ChangedItemsRequest, DownloadedAttachment, EdgeRequestContext, ExternalAction,
    ExternalActionKind, ExternalAttachmentRef, ExternalScope, ExternalVisibility,
    IntegrationReasonCode, IssueSource, LinkCursorState, LinkFilterConfig, LinkMappingConfig,
    SourceError, TicketKind, TicketPriority,
};
use checklist_integration_github::GitHubIssueSource;

use crate::adapter::{default_ctx, fetch_issue_101, pat_cred, sudoku_scope};
use crate::server::FakeGitHubServer;

#[tokio::test]
async fn full_fetch_includes_comments_timeline_prs_and_sub_issues() {
    let server = FakeGitHubServer::start().await;
    let source = server.source();
    let ctx = default_ctx(1_798_281_000);
    let item = fetch_issue_101(&source, &ctx).await;
    assert_eq!(item.external_id, "101");
    assert_eq!(item.external_key, "acme/sudoku#101");
    assert_eq!(item.milestone.as_deref(), Some("v2.4"));
    assert_eq!(item.issue_type.as_deref(), Some("Bug"));
    assert_eq!(item.counts.as_ref().and_then(|c| c.reactions), Some(7));
    assert_eq!(item.comments.len(), 2);
    assert_eq!(
        item.comments[1].checklist_marker.as_deref(),
        Some("existing-marker-9002")
    );
    assert!(item.timeline_refs.iter().any(|r| {
        r.kind == "linked_pull_request" && r.external_key.as_deref() == Some("acme/sudoku#102")
    }));
    assert!(item.timeline_refs.iter().any(|r| {
        r.kind == "sub_issue" && r.external_key.as_deref() == Some("acme/sudoku#201")
    }));
    for key in ["issue", "comments", "timeline", "sub_issues"] {
        assert!(item.raw_payloads.contains_key(key), "missing raw {key}");
    }
    assert_eq!(item.attachments.len(), 4);

    let item_103 = source
        .fetch_item_full(&ctx, &pat_cred(), &sudoku_scope(), "103")
        .await
        .expect("fetch issue without sub_issues");
    assert_eq!(item_103.external_id, "103");
}

#[tokio::test]
async fn attachment_redirects_strip_auth_and_reject_disallowed_hosts() {
    let server = FakeGitHubServer::start().await;
    let source = server.source();
    let ctx = default_ctx(1_798_281_000);
    let item = fetch_issue_101(&source, &ctx).await;
    let redirect_ref = item
        .attachments
        .iter()
        .find(|a| a.filename == "redirect-ok.png")
        .expect("redirect attachment");
    let dl = download_to_memory(&source, &ctx, redirect_ref)
        .await
        .expect("download redirected attachment");
    assert_eq!(dl.bytes_written, 12);
    assert!(dl.sha256_hex.is_some());
    assert_eq!(
        server.state.attachment_auth_log().await,
        vec![
            (
                "github.com/user-attachments/assets/redirect-ok.png".to_owned(),
                true
            ),
            (
                "objects.githubusercontent.com/signed/redirect-ok.png".to_owned(),
                false
            ),
        ]
    );
    let evil_redirect = ExternalAttachmentRef {
        external_attachment_id: None,
        filename: "redirect-evil.png".to_owned(),
        media_type: Some("image/png".to_owned()),
        declared_bytes: None,
        download_url: "https://github.com/user-attachments/assets/redirect-evil.png".to_owned(),
        requires_provider_auth: true,
        skip_reason: None,
    };
    let err = download_to_memory(&source, &ctx, &evil_redirect)
        .await
        .unwrap_err();
    assert_eq!(
        err.reason_code(),
        Some(IntegrationReasonCode::AttachmentHostDisallowed)
    );
}

async fn download_to_memory(
    source: &GitHubIssueSource,
    ctx: &EdgeRequestContext,
    attachment: &ExternalAttachmentRef,
) -> Result<DownloadedAttachment, SourceError> {
    let mut sink = BoundedMemorySink::new(&attachment.filename, 4096);
    source
        .download_attachment(
            ctx,
            &pat_cred(),
            AttachmentDownloadRequest {
                scope: &sudoku_scope(),
                attachment,
                max_bytes: 4096,
            },
            &mut sink,
        )
        .await
}

#[tokio::test]
async fn issue_form_mapping_labels_issue_type_and_link_overrides() {
    let server = FakeGitHubServer::start().await;
    let source = server.source();
    let ctx = default_ctx(1_798_281_000);
    let bug_item = fetch_issue_101(&source, &ctx).await;
    let mapped = source.map_item_to_draft(&bug_item, &LinkMappingConfig::default());
    assert_eq!(mapped.kind, TicketKind::Bug);
    assert_eq!(mapped.priority, TicketPriority::High);
    assert_eq!(
        mapped.starter_fields.reproduction.as_deref(),
        Some("1. Open daily puzzle\n2. Tap hint")
    );
    assert_eq!(
        mapped.starter_fields.expected.as_deref(),
        Some("Hint highlights a valid cell.")
    );
    assert_eq!(
        mapped.starter_fields.actual.as_deref(),
        Some("App crashes immediately.")
    );
    assert_eq!(
        mapped.starter_fields.build.as_deref(),
        Some("2.4.1 (build 98)")
    );
    assert_eq!(
        mapped.starter_fields.platform.as_deref(),
        Some("macOS 15.2")
    );
    assert_eq!(mapped.tags, vec!["source:github"]);

    let typed_item = source
        .fetch_item_full(&ctx, &pat_cred(), &sudoku_scope(), "107")
        .await
        .expect("fetch 107");
    let from_type = source.map_item_to_draft(&typed_item, &LinkMappingConfig::default());
    assert_eq!(from_type.kind, TicketKind::Bug);

    let overridden = source.map_item_to_draft(
        &typed_item,
        &LinkMappingConfig {
            label_kind_overrides: BTreeMap::from([("triage".to_owned(), TicketKind::Work)]),
            label_priority_overrides: BTreeMap::from([(
                "triage".to_owned(),
                TicketPriority::Urgent,
            )]),
            ..LinkMappingConfig::default()
        },
    );
    assert_eq!(overridden.kind, TicketKind::Work);
    assert_eq!(overridden.priority, TicketPriority::Urgent);
}

#[tokio::test]
async fn actions_close_completed_not_planned_reopen_idempotency_and_gone_items() {
    let server = FakeGitHubServer::start().await;
    let source = server.source();
    let ctx = default_ctx(1_798_281_000);
    let scope = sudoku_scope();

    let not_planned = ExternalAction {
        kind: ExternalActionKind::CloseNotPlanned,
        idempotency_marker: "act-not-planned-1".to_owned(),
        comment_body: "Closing as out of scope.".to_owned(),
        commit_sha: None,
        resolve_preference: None,
    };
    let r1 = source
        .apply_action(&ctx, &pat_cred(), &scope, "103", &not_planned)
        .await
        .expect("close not_planned");
    assert_eq!(r1.applied_via, Some(ActionAppliedVia::Executed));
    let r2 = source
        .apply_action(&ctx, &pat_cred(), &scope, "103", &not_planned)
        .await
        .expect("replay close not_planned");
    assert_eq!(r2.applied_via, Some(ActionAppliedVia::AlreadyAppliedMarker));

    let reopen = ExternalAction {
        kind: ExternalActionKind::Reopen,
        idempotency_marker: "act-reopen-1".to_owned(),
        comment_body: "Reopened.".to_owned(),
        commit_sha: None,
        resolve_preference: None,
    };
    let r3 = source
        .apply_action(&ctx, &pat_cred(), &scope, "103", &reopen)
        .await
        .expect("reopen");
    assert_eq!(r3.applied_via, Some(ActionAppliedVia::Executed));

    let patches = server.state.patch_log().await;
    assert_eq!(patches.len(), 2);
    assert_eq!(patches[0].1["state"], "closed");
    assert_eq!(patches[0].1["state_reason"], "not_planned");
    assert_eq!(patches[1].1["state"], "open");
    assert_eq!(patches[1].1["state_reason"], "reopened");

    let gone = source
        .apply_action(&ctx, &pat_cred(), &scope, "106", &reopen)
        .await
        .expect("deleted issue action");
    assert_eq!(gone.state, ActionReceiptState::Skipped);
    assert_eq!(gone.applied_via, Some(ActionAppliedVia::ItemGone));
    assert_eq!(
        gone.reason_code,
        Some(IntegrationReasonCode::ItemDeletedOrTransferred)
    );
}

#[tokio::test]
async fn transferred_deleted_pr_and_rate_limit_403_reset_handled_cleanly() {
    let server = FakeGitHubServer::start().await;
    let source = server.source();
    let ctx = default_ctx(1_798_281_000);
    let scope = sudoku_scope();

    for id in ["102", "105", "106"] {
        let err = source
            .fetch_item_full(&ctx, &pat_cred(), &scope, id)
            .await
            .unwrap_err();
        assert_eq!(
            err.reason_code(),
            Some(IntegrationReasonCode::ItemDeletedOrTransferred),
            "expected item_deleted_or_transferred for {id}"
        );
    }

    server.state.set_rate_limit_mode_403(true).await;
    let rl_scope = ExternalScope {
        canonical_id: "acme/rate-limited".to_owned(),
        display_name: "acme/rate-limited".to_owned(),
        visibility: ExternalVisibility::Public,
        host: "github.com".to_owned(),
        metadata: BTreeMap::new(),
    };
    let cursor = LinkCursorState::default();
    let filters = LinkFilterConfig::default();
    let rl_err = source
        .list_changed_items(
            &ctx,
            &pat_cred(),
            ChangedItemsRequest {
                scope: &rl_scope,
                cursor: &cursor,
                filters: &filters,
                limit: 10,
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(
        rl_err,
        SourceError::RateLimited {
            retry_after_at: Some(ts),
            ..
        } if ts.unix_timestamp() == 1_798_300_000
    ));
}
