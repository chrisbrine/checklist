//! Sentry write-back action tests: resolve fallback ladder, idempotent unresolve/notes,
//! regression detection, unsupported action refusal, and Retry-After handling.

use serde_json::json;

use checklist_integration_core::{
    ActionAppliedVia, ActionReceiptState, ChangedItemsRequest, ExternalAction, ExternalActionKind,
    IntegrationReasonCode, IssueSource, LinkCursorState, LinkFilterConfig, ResolvePreference,
    SourceError,
};

use crate::behavior::spawn_split_region_adapter;
use crate::fixtures::{base_ctx, primary_scope, rate_limited_scope, valid_cred};

#[tokio::test]
async fn resolve_ladder_in_commit_and_next_release() {
    let (source, _, regional_state) = spawn_split_region_adapter("us.sentry.io").await;
    let ctx = base_ctx("us.sentry.io");
    let cred = valid_cred();
    let scope = primary_scope("us.sentry.io");
    let r1 = source
        .apply_action(
            &ctx,
            &cred,
            &scope,
            "1001",
            &ExternalAction {
                kind: ExternalActionKind::Resolve,
                idempotency_marker: "res-commit-1".to_owned(),
                comment_body: "Fixed in 1234567.".to_owned(),
                commit_sha: Some("1234567890abcdef".to_owned()),
                resolve_preference: None,
            },
        )
        .await
        .expect("inCommit resolve");
    assert_eq!(r1.applied_via, Some(ActionAppliedVia::Executed));
    assert!(r1.text.contains("in commit 1234567"));

    regional_state.lock().expect("lock").repos.clear();
    let r2 = source
        .apply_action(
            &ctx,
            &cred,
            &scope,
            "1001",
            &ExternalAction {
                kind: ExternalActionKind::Resolve,
                idempotency_marker: "res-next-2".to_owned(),
                comment_body: "Fixed for next release.".to_owned(),
                commit_sha: Some("1234567890abcdef".to_owned()),
                resolve_preference: Some(ResolvePreference::InCommit),
            },
        )
        .await
        .expect("inNextRelease fallback resolve");
    assert!(r2.text.contains("in next release"));

    let puts = regional_state.lock().expect("lock").recorded_puts.clone();
    assert_eq!(
        puts[0].1["statusDetails"]["inCommit"]["repository"].as_str(),
        Some("acme/sudoku")
    );
    assert_eq!(
        puts[1].1["statusDetails"]["inNextRelease"].as_bool(),
        Some(true)
    );
}

#[tokio::test]
async fn resolve_ladder_falls_back_to_plain_and_rejects_unsupported_close() {
    let (source, _, regional_state) = spawn_split_region_adapter("us.sentry.io").await;
    {
        let mut guard = regional_state.lock().expect("lock");
        guard.repos.clear();
        guard.releases.clear();
    }
    let ctx = base_ctx("us.sentry.io");
    let cred = valid_cred();
    let scope = primary_scope("us.sentry.io");
    let r3 = source
        .apply_action(
            &ctx,
            &cred,
            &scope,
            "1002",
            &ExternalAction {
                kind: ExternalActionKind::Resolve,
                idempotency_marker: "res-plain-3".to_owned(),
                comment_body: "Resolved.".to_owned(),
                commit_sha: None,
                resolve_preference: Some(ResolvePreference::Plain),
            },
        )
        .await
        .expect("plain resolve");
    assert!(r3.text.starts_with("Resolved Sentry issue."));
    let puts = regional_state.lock().expect("lock").recorded_puts.clone();
    assert_eq!(puts[0].1["status"].as_str(), Some("resolved"));
    assert_eq!(puts[0].1["statusDetails"], json!({}));

    let close_err = source
        .apply_action(
            &ctx,
            &cred,
            &scope,
            "1002",
            &ExternalAction {
                kind: ExternalActionKind::CloseCompleted,
                idempotency_marker: "bad-close".to_owned(),
                comment_body: "Closed.".to_owned(),
                commit_sha: None,
                resolve_preference: None,
            },
        )
        .await
        .expect_err("close unsupported on Sentry");
    assert!(matches!(close_err, SourceError::ActionUnsupported(_)));
}

#[tokio::test]
async fn unresolve_notes_idempotency_regression_and_retry_after_header() {
    let (source, _, regional_state) = spawn_split_region_adapter("us.sentry.io").await;
    let ctx = base_ctx("us.sentry.io");
    let cred = valid_cred();
    let scope = primary_scope("us.sentry.io");
    let unresolve = ExternalAction {
        kind: ExternalActionKind::Unresolve,
        idempotency_marker: "unres-42".to_owned(),
        comment_body: "Reopened after regression check.".to_owned(),
        commit_sha: None,
        resolve_preference: None,
    };
    let first = source
        .apply_action(&ctx, &cred, &scope, "3001", &unresolve)
        .await
        .expect("first unresolve");
    assert_eq!(first.state, ActionReceiptState::Applied);
    assert_eq!(first.applied_via, Some(ActionAppliedVia::Executed));
    let replay = source
        .apply_action(&ctx, &cred, &scope, "3001", &unresolve)
        .await
        .expect("replay unresolve");
    assert_eq!(
        replay.applied_via,
        Some(ActionAppliedVia::AlreadyAppliedMarker)
    );
    let regressed = source
        .fetch_item_full(&ctx, &cred, &scope, "3001")
        .await
        .expect("fetch regressed");
    assert!(regressed.regression_of_resolved);
    assert_eq!(regressed.comments.len(), 1);
    assert_eq!(
        regressed.comments[0].checklist_marker.as_deref(),
        Some("unres-42")
    );

    regional_state.lock().expect("lock").use_retry_after_header = true;
    let rl_err = source
        .list_changed_items(
            &ctx,
            &cred,
            ChangedItemsRequest {
                scope: &rate_limited_scope("us.sentry.io"),
                cursor: &LinkCursorState::default(),
                filters: &LinkFilterConfig::default(),
                limit: 10,
            },
        )
        .await
        .expect_err("rate limited");
    assert_eq!(
        rl_err.reason_code(),
        Some(IntegrationReasonCode::RateLimited)
    );
    assert_eq!(
        rl_err.retry_after(),
        Some(ctx.observed_at + time::Duration::seconds(120))
    );
}
