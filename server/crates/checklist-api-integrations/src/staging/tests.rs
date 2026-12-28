use super::*;
use checklist_integration_github::github_manifest;
use checklist_integration_sentry::sentry_manifest;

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
