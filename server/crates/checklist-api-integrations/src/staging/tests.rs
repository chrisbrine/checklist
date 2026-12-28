use super::*;
use checklist_integration_github::github_manifest;
use checklist_integration_sentry::sentry_manifest;

#[test]
fn stdin_allows_explicit_app_installations_only_on_supported_providers() {
    let app = Some(Ck::GithubAppInstallation);
    let gh = github_manifest();
    assert_eq!(
        resolve_kind(&gh, Smk::Token, app).unwrap(),
        Ck::GithubAppInstallation
    );
    assert!(resolve_kind(&sentry_manifest(), Smk::Token, app).is_err());
    for refused in [Ck::VaultReference, Ck::OauthToken] {
        assert!(resolve_kind(&gh, Smk::Token, Some(refused)).is_err());
    }
}

#[test]
fn oauth_uses_dedicated_credential_kind_without_changing_token_defaults() {
    for (manifest, token) in [
        (github_manifest(), Ck::FineGrainedPat),
        (sentry_manifest(), Ck::InternalIntegrationToken),
    ] {
        assert_eq!(resolve_kind(&manifest, Smk::Token, None).unwrap(), token);
        for method in ["oauth_start", "oauth_poll"] {
            let kind = serde_json::from_value(json!(method)).expect("device authorization method");
            let selected = resolve_kind(&manifest, kind, None).unwrap();
            assert_eq!(json!(selected), "oauth_token");
            assert!(resolve_kind(&manifest, kind, Some(token)).is_err());
            assert!(resolve_kind(&manifest, Smk::Token, Some(selected)).is_err());
        }
    }
}
