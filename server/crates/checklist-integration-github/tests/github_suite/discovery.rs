//! Account discovery over a loopback GitHub API.

use axum::{
    Json,
    extract::Query,
    response::{IntoResponse, Response},
};
use checklist_integration_core::{
    CredentialKind, IssueSource, ResolvedCredential, SourceError, source::ScopeDiscovery,
};
use checklist_integration_github::GitHubAppCredential;
use serde_json::json;
use std::collections::BTreeMap;

use crate::{
    adapter::{default_ctx, pat_cred},
    fixtures,
    server::{FakeGitHubServer, add_next_link},
};

pub(crate) async fn memberships(Query(params): Query<BTreeMap<String, String>>) -> Response {
    if params["page"] == "1" {
        let mut reply = Json(json!([{"login":"Empty-team"}])).into_response();
        add_next_link(&mut reply, "/user/orgs", 2, 2);
        return reply;
    }
    Json(json!([{"login":"Acme"}])).into_response()
}

fn request() -> ScopeDiscovery {
    ScopeDiscovery {
        organization: None,
        query: None,
        cursor: None,
        limit: 2,
    }
}

#[tokio::test]
async fn memberships_then_reachable_owners_including_personal_repositories() {
    let mock = FakeGitHubServer::start().await;
    let source = mock.source();
    let mut req = request();
    let mut ids = vec![];
    let ctx = default_ctx(1_798_281_000);
    for _ in 0..4 {
        let result = source
            .discover_scopes(&ctx, &pat_cred(), &req)
            .await
            .unwrap();
        ids.extend(result.scopes.into_iter().map(|row| row.canonical_id));
        req.cursor = result.next_cursor;
    }
    assert_eq!(
        ids,
        [
            "empty-team",
            "acme",
            "acme/sudoku",
            "acme/internal-tools",
            "acme/rate-limited",
            "solo/me"
        ]
    );
    assert!(req.cursor.is_none());
}

#[tokio::test]
async fn app_is_neutral_and_resolves_owner_on_later_installation_pages() {
    let mock = FakeGitHubServer::start().await;
    let source = mock.source();
    let ctx = default_ctx(1_798_281_000);
    let app = GitHubAppCredential {
        app_id: 778899,
        private_key_pem: fixtures::test_pkcs1_pem(),
        installation_id: None,
        app_slug: Some("checklist-app".into()),
        account_login: None,
    };
    let cred = ResolvedCredential::new(
        CredentialKind::GithubAppInstallation,
        serde_json::to_string(&app).unwrap(),
        "api.github.com",
    );
    let account = source.validate_credential(&ctx, &cred).await.unwrap();
    assert_eq!(account.account_display, "checklist-app");
    assert_eq!(mock.state.app_token_mints().await, 0);
    let mut req = request();
    let page = source.discover_scopes(&ctx, &cred, &req).await.unwrap();
    assert_eq!(page.scopes[0].canonical_id, "elsewhere");
    req.cursor = page.next_cursor;
    let next = source.discover_scopes(&ctx, &cred, &req).await.unwrap();
    assert_eq!(next.scopes[0].canonical_id, "acme");
    req.cursor = None;
    req.organization = Some("unknown".into());
    assert!(matches!(
        source.discover_scopes(&ctx, &cred, &req).await,
        Err(SourceError::ScopeNotFound { .. })
    ));
    assert_eq!(mock.state.app_token_mints().await, 0);
    req.organization = Some("Acme".into());
    let repos = source.discover_scopes(&ctx, &cred, &req).await.unwrap();
    assert_eq!(repos.scopes[0].canonical_id, "acme/sudoku");
    assert_eq!(mock.state.app_token_mints().await, 1);
}
