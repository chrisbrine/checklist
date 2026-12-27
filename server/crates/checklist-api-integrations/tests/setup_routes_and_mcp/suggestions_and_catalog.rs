//! Workspace git-remote scope suggestion and refusal-code round-trip tests.

use std::collections::BTreeMap;

use checklist_api_integrations::suggestions::{
    WorkspaceSuggestionHints, parse_git_config_remotes, parse_git_remote_url, suggest_scopes,
};
use checklist_integration_core::{ExternalScope, ExternalVisibility};

#[test]
fn parses_gitea_origin_github_mirror_and_ssh_git_remotes() {
    let gitea = parse_git_remote_url(
        "https://git.nalgrove.home.arpa/chris/checklist.git",
        Some("origin"),
    )
    .expect("gitea https");
    assert_eq!(gitea.host, "git.nalgrove.home.arpa");
    assert_eq!(gitea.canonical_scope, "chris/checklist");
    assert_eq!(gitea.remote_name.as_deref(), Some("origin"));

    let gh_scp =
        parse_git_remote_url("git@github.com:ChrisBrine/Checklist.git", Some("github")).unwrap();
    assert_eq!(gh_scp.host, "github.com");
    assert_eq!(gh_scp.canonical_scope, "chrisbrine/checklist");

    let gh_ssh =
        parse_git_remote_url("ssh://git@github.com:22/acme/sudoku.git", Some("mirror")).unwrap();
    assert_eq!(gh_ssh.host, "github.com");
    assert_eq!(gh_ssh.canonical_scope, "acme/sudoku");

    // Rejects embedded basic-auth credentials in remote URLs.
    assert!(parse_git_remote_url("https://user:ghp_secret@github.com/a/b.git", None).is_none());

    let cfg = r#"
[core]
    bare = false
[remote "origin"]
    url = https://git.nalgrove.home.arpa/chris/checklist.git
[remote "github"]
    url = git@github.com:chrisbrine/checklist.git
"#;
    let remotes = parse_git_config_remotes(cfg);
    assert_eq!(remotes.len(), 2);
    assert_eq!(remotes[0].canonical_scope, "chris/checklist");
    assert_eq!(remotes[1].canonical_scope, "chrisbrine/checklist");
}

#[test]
fn suggest_scopes_ranks_gitea_github_and_sentry_slug_matches() {
    let hints = WorkspaceSuggestionHints {
        git_remotes: vec![
            (
                Some("origin".into()),
                "https://git.nalgrove.home.arpa/chris/checklist.git".into(),
            ),
            (
                Some("github".into()),
                "git@github.com:chrisbrine/checklist.git".into(),
            ),
        ],
        workspace_slugs: vec!["Checklist".into()],
    };

    let mut pub_scope = scope("chrisbrine/checklist", "api.github.com");
    pub_scope.visibility = ExternalVisibility::Public;
    let gh_scopes = vec![
        scope("chrisbrine/other", "api.github.com"),
        pub_scope,
        scope("acme/checklist", "api.github.com"),
    ];
    let gh_sugs = suggest_scopes("github", "api.github.com", &gh_scopes, &hints);
    assert_eq!(gh_sugs.len(), 2);
    assert_eq!(gh_sugs[0].canonical_id, "chrisbrine/checklist");
    assert_eq!(gh_sugs[0].visibility, ExternalVisibility::Public);
    assert_eq!(gh_sugs[0].reason, "git_remote_exact");
    assert_eq!(gh_sugs[1].canonical_id, "acme/checklist");
    assert_eq!(gh_sugs[1].visibility, ExternalVisibility::Private);
    assert_eq!(gh_sugs[1].reason, "git_remote_repo_slug");

    let gitea_scopes = vec![
        scope("chris/checklist", "git.nalgrove.home.arpa"),
        scope("chris/unrelated", "git.nalgrove.home.arpa"),
    ];
    let gt_sugs = suggest_scopes("gitea", "git.nalgrove.home.arpa", &gitea_scopes, &hints);
    assert_eq!(gt_sugs.len(), 1);
    assert_eq!(gt_sugs[0].canonical_id, "chris/checklist");
    assert_eq!(gt_sugs[0].remote_name.as_deref(), Some("origin"));

    let sentry_scopes = vec![
        scope("acme/checklist", "sentry.io"),
        scope("acme/billing", "sentry.io"),
    ];
    let se_sugs = suggest_scopes("sentry", "sentry.io", &sentry_scopes, &hints);
    assert_eq!(se_sugs.len(), 1);
    assert_eq!(se_sugs[0].canonical_id, "acme/checklist");
    assert_eq!(se_sugs[0].reason, "sentry_slug_match");
}

fn scope(id: &str, host: &str) -> ExternalScope {
    ExternalScope {
        canonical_id: id.into(),
        display_name: id.into(),
        visibility: ExternalVisibility::Private,
        host: host.into(),
        metadata: BTreeMap::new(),
    }
}

#[test]
fn all_integration_refusal_codes_round_trip_through_read_error_and_status() {
    use checklist_api_integrations::error::{ApiError, status_for_wire_code};
    use checklist_integration_core::IntegrationRefusalCode as R;
    use checklist_store_projects::ReadError;

    let all = [
        R::IntegrationProviderUnknown,
        R::IntegrationProviderDisabled,
        R::IntegrationCredentialInMcpArg,
        R::IntegrationCredentialHandleInvalid,
        R::IntegrationCredentialValidationFailed,
        R::IntegrationScopeAlreadyLinked,
        R::IntegrationItemAlreadyLinked,
        R::IntegrationLinkPausedRestore,
        R::IntegrationCheckIntervalInvalid,
        R::IntegrationActionUnsupported,
        R::IntegrationEdgeUnavailable,
        R::IntegrationWebhookSignatureInvalid,
        R::IntegrationOwnerOrOrchestratorRequired,
        R::HumanChannelRequired,
    ];
    for code in all {
        let err = ApiError::from(code).into_read_error();
        let ReadError::Rule(wire, _) = err else {
            panic!("expected ReadError::Rule for {code}");
        };
        assert_eq!(wire, code.as_str(), "static_wire_code dropped {code}");
        assert_eq!(
            status_for_wire_code(wire).as_u16(),
            code.http_status(),
            "status mismatch for {code}"
        );
    }
}
