//! Test both membership names and reachable repository owners.
use super::intake_and_actions::{mock_source, test_ctx, valid_cred};
use super::mock_server::spawn_mock_gitea;
use checklist_integration_core::{ExternalVisibility, IssueSource, source::ScopeDiscovery};
use checklist_integration_gitea::git_remote::project_discovery;

#[tokio::test]
async fn membership_and_personal_repository_pages_preserve_the_provider_cursor() {
    let mock = spawn_mock_gitea().await;
    let source = mock_source(&mock.origin);
    let mut req = ScopeDiscovery {
        organization: None,
        query: None,
        cursor: None,
        limit: 1,
    };
    for expected in ["alpha", "legacy", "chris", "chris"] {
        let mut page = source
            .discover_scopes(&test_ctx(), &valid_cred(), &req)
            .await
            .unwrap();
        project_discovery(&req, &mut page);
        assert_eq!(page.scopes[0].canonical_id, expected);
        assert!(page.scopes[0].metadata.is_empty());
        req.cursor = page.next_cursor;
    }
    assert!(req.cursor.is_none());
    req.organization = Some("CHRIS".into());
    req.query = Some("docs".into());
    let mut first = source
        .discover_scopes(&test_ctx(), &valid_cred(), &req)
        .await
        .unwrap();
    project_discovery(&req, &mut first);
    assert!(first.scopes.is_empty() && first.has_more);
    req.cursor = first.next_cursor;
    let mut next = source
        .discover_scopes(&test_ctx(), &valid_cred(), &req)
        .await
        .unwrap();
    project_discovery(&req, &mut next);
    assert_eq!(next.scopes[0].canonical_id, "chris/public-docs");
    assert_eq!(next.scopes[0].visibility, ExternalVisibility::Public);
    req.organization = Some("chri".into());
    project_discovery(&req, &mut next);
    assert!(next.scopes.is_empty());
}
