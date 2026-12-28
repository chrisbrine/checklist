//! Authorization, pagination and control-plane routing with two regions.
use crate::behavior::spawn_split_region_adapter;
use crate::fixtures::{base_ctx, valid_cred};
use checklist_integration_core::{IssueSource, SourceError, source::ScopeDiscovery};

#[tokio::test]
async fn explicit_org_is_revalidated_across_regions_and_project_pages() {
    let (source, control, regional) = spawn_split_region_adapter("de.sentry.io").await;
    control.lock().unwrap().second_region = Some("https://us.sentry.io".into());
    let ctx = base_ctx("de.sentry.io");
    let mut cred = valid_cred();
    cred.account_hint = Some("Acme Corp (acme)".into());
    let account = source.validate_credential(&ctx, &cred).await.unwrap();
    assert_eq!(account.host, "sentry.io");
    assert!(account.resolved_api_host.is_none());
    let mut req = ScopeDiscovery {
        organization: None,
        query: None,
        cursor: None,
        limit: 1,
    };
    let first = source.discover_scopes(&ctx, &cred, &req).await.unwrap();
    assert_eq!(first.scopes[0].canonical_id, "acme");
    req.cursor = first.next_cursor;
    let second = source.discover_scopes(&ctx, &cred, &req).await.unwrap();
    assert_eq!(second.scopes[0].display_name, "Beta HQ");
    req.cursor = None;
    req.organization = Some("BETA".into());
    let projects = source.discover_scopes(&ctx, &cred, &req).await.unwrap();
    assert_eq!(projects.scopes[0].canonical_id, "beta/sudoku-ios");
    assert_eq!(projects.scopes[0].host, "us.sentry.io");
    req.cursor = projects.next_cursor;
    let rest = source.discover_scopes(&ctx, &cred, &req).await.unwrap();
    assert_eq!(rest.scopes[0].canonical_id, "beta/sudoku-api");
    assert!(!rest.has_more);
    control.lock().unwrap().second_region = Some("https://de.sentry.io".into());
    assert!(matches!(
        source.discover_scopes(&ctx, &cred, &req).await,
        Err(SourceError::InvalidInput {
            field: "cursor",
            ..
        })
    ));
    control.lock().unwrap().second_region = None;
    req.cursor = None;
    assert!(matches!(
        source.discover_scopes(&ctx, &cred, &req).await,
        Err(SourceError::ScopeNotFound { .. })
    ));
    assert!(regional.lock().unwrap().hit_paths.is_empty());
}

#[tokio::test]
async fn legacy_listing_walks_all_organizations_and_ignores_display_labels() {
    let (source, control, _) = spawn_split_region_adapter("de.sentry.io").await;
    control.lock().unwrap().second_region = Some("https://us.sentry.io".into());
    let ctx = base_ctx("sentry.io");
    let mut cred = valid_cred();
    cred.account_hint = Some("Not a slug".into());
    let first = source
        .list_scopes(&ctx, &cred, None, None, 10)
        .await
        .unwrap();
    assert_eq!(first.scopes[0].canonical_id, "acme/sudoku-ios");
    let second = source
        .list_scopes(&ctx, &cred, None, first.next_cursor.as_deref(), 10)
        .await
        .unwrap();
    assert_eq!(second.scopes[0].canonical_id, "beta/sudoku-ios");
    assert!(!second.has_more);
}

#[tokio::test]
async fn account_inventory_can_continue_past_an_inaccessible_organization() {
    let (source, _) = limited_access(true, &["acme"]).await;
    let ctx = base_ctx("sentry.io");
    let cred = valid_cred();
    let first = source
        .list_scopes(&ctx, &cred, None, None, 25)
        .await
        .unwrap();
    assert!(first.scopes.is_empty() && first.has_more);
    let next = source
        .list_scopes(&ctx, &cred, None, first.next_cursor.as_deref(), 25)
        .await
        .unwrap();
    assert_eq!(next.scopes[0].canonical_id, "beta/sudoku-ios");
    let request = ScopeDiscovery {
        organization: Some("acme".into()),
        query: None,
        cursor: None,
        limit: 25,
    };
    assert!(matches!(
        source.discover_scopes(&ctx, &cred, &request).await,
        Err(SourceError::PermissionMissing { .. })
    ));
}

#[tokio::test]
async fn missing_auth_scopes_accept_any_readable_organization_in_either_order_or_page() {
    for (denied, split, readable, probes) in [
        ("acme", false, "beta", 2),
        ("beta", false, "acme", 1),
        ("acme", true, "beta", 2),
    ] {
        let (source, region) = limited_access(split, &[denied]).await;
        let account = source
            .validate_credential(&base_ctx("sentry.io"), &valid_cred())
            .await
            .unwrap();
        assert_eq!(account.host, "sentry.io");
        assert_eq!(account.account_display, "Sentry account");
        assert_eq!(account.resolved_api_host, None);
        let hits = &region.lock().unwrap().hit_paths;
        assert_eq!(hits.len(), probes);
        assert_eq!(
            hits.last().unwrap(),
            &format!("/api/0/organizations/{readable}/projects/")
        );
    }
}

#[tokio::test]
async fn missing_auth_scopes_with_no_readable_organization_refuses_after_the_last_page() {
    let (source, region) = limited_access(true, &["acme", "beta"]).await;
    let error = source
        .validate_credential(&base_ctx("sentry.io"), &valid_cred())
        .await
        .unwrap_err();
    assert!(
        matches!(error, SourceError::PermissionMissing { missing_permissions, .. }
        if missing_permissions == ["Project: read"])
    );
    assert_eq!(region.lock().unwrap().hit_paths.len(), 2);
}

async fn limited_access(
    split: bool,
    denied: &[&str],
) -> (
    checklist_integration_sentry::SentryIssueSource,
    crate::server::SharedState,
) {
    let (source, control, region) = spawn_split_region_adapter("de.sentry.io").await;
    let mut state = control.lock().unwrap();
    state.omit_scopes = true;
    state.second_region = Some("https://de.sentry.io".into());
    state.one_org_per_page = split;
    region.lock().unwrap().denied_orgs = denied.iter().map(|org| org.to_string()).collect();
    (source, region)
}
