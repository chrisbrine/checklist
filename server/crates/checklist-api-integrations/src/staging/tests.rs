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

#[test]
fn stage_input_restricts_connection_id_to_oauth_start_and_refuses_internal_fields() {
    let ok: StageInput = serde_json::from_value(json!({
        "provider_id": "github",
        "method_kind": "oauth_start",
        "secret_payload": "start",
        "connection_id": "04dc55bf-1b5f-45fd-bbfd-dc1a5c0a058a"
    }))
    .expect("valid oauth_start with connection_id");
    assert!(validate_meta(&ok).is_ok());

    for bad_method in ["oauth_poll", "token", "app_flow_code"] {
        let bad: StageInput = serde_json::from_value(json!({
            "provider_id": "github",
            "method_kind": bad_method,
            "secret_payload": "opaque",
            "connection_id": "04dc55bf-1b5f-45fd-bbfd-dc1a5c0a058a"
        }))
        .unwrap();
        assert!(
            validate_meta(&bad).is_err(),
            "{bad_method} must reject connection_id"
        );
    }

    let bad_id: StageInput = serde_json::from_value(json!({
        "provider_id": "github",
        "method_kind": "oauth_start",
        "secret_payload": "start",
        "connection_id": "bad id with spaces"
    }))
    .unwrap();
    assert!(validate_meta(&bad_id).is_err());

    for forbidden in ["saved_oauth_client_id", "saved_oauth_ciphertext"] {
        let res: Result<StageInput, _> = serde_json::from_value(json!({
            "provider_id": "github",
            "method_kind": "oauth_start",
            "secret_payload": "start",
            forbidden: "Ov23liClient0001"
        }));
        assert!(res.is_err(), "client StageInput must reject {forbidden}");
    }
}
