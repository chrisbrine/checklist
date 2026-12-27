//! Regression tests for Gitea 28.4.0 JSON `null` list responses (CL-938 Bug A).

use checklist_integration_core::{
    ActionAppliedVia, ChangedItemsRequest, ExternalAction, ExternalActionKind, IssueSource,
    LinkCursorState, LinkFilterConfig,
};

use crate::gitea_adapter::intake_and_actions::{mock_source, primary_scope, test_ctx, valid_cred};
use crate::gitea_adapter::mock_server::spawn_mock_gitea;

#[tokio::test]
async fn gitea_null_json_lists_decode_as_empty_across_intake_scopes_and_actions() {
    let server = spawn_mock_gitea().await;
    server.state.lock().expect("lock").return_null_empty_lists = true;
    let source = mock_source(&server.origin);
    let (ctx, cred, scope) = (test_ctx(), valid_cred(), primary_scope());

    // 1. Plain issue #12 with literal `null` for /comments, /timeline, and /assets succeeds.
    let item = source
        .fetch_item_full(&ctx, &cred, &scope, "12")
        .await
        .expect("fetch_item_full must decode null timeline/comments/assets as empty");
    assert_eq!(item.external_id, "12");
    assert!(item.comments.is_empty());
    assert!(item.timeline_refs.is_empty());
    assert!(item.attachments.is_empty());

    // 2. Write-back comment scan on issue #15 when /comments returns literal `null` succeeds.
    let action = ExternalAction {
        kind: ExternalActionKind::Comment,
        idempotency_marker: "null_comments_marker".to_owned(),
        comment_body: "Fixed cleanly.".to_owned(),
        commit_sha: None,
        resolve_preference: None,
    };
    let receipt = source
        .apply_action(&ctx, &cred, &scope, "15", &action)
        .await
        .expect("apply_action must decode null /comments as empty");
    assert_eq!(receipt.applied_via, Some(ActionAppliedVia::Executed));

    // 3. Empty /issues returning literal `null` succeeds cleanly.
    server.state.lock().expect("lock").issues.clear();
    let changed = source
        .list_changed_items(
            &ctx,
            &cred,
            ChangedItemsRequest {
                scope: &scope,
                cursor: &LinkCursorState::default(),
                filters: &LinkFilterConfig::default(),
                limit: 50,
            },
        )
        .await
        .expect("list_changed_items must decode null /issues as empty");
    assert!(changed.items.is_empty());
    assert!(!changed.has_more);

    // 4. Empty /user/repos (`null`) and /repos/search (`{"ok":true,"data":null}`) both succeed.
    server.state.lock().expect("lock").force_empty_repos = true;
    let user_repos = source
        .list_scopes(&ctx, &cred, None, None, 50)
        .await
        .expect("list_scopes must decode null /user/repos as empty");
    assert!(user_repos.scopes.is_empty());
    let search_repos = source
        .list_scopes(&ctx, &cred, Some("nonexistent"), None, 50)
        .await
        .expect("list_scopes must decode null search data as empty");
    assert!(search_repos.scopes.is_empty());
}
