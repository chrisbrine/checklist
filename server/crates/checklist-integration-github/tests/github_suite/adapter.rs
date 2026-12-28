//! Manifest registration, GitHub App manifest/JWT, token caching and installation diagnostics.

use std::collections::BTreeMap;
use std::sync::Arc;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use checklist_integration_core::{
    CredentialKind, DEFAULT_MAX_RESPONSE_BYTES, EdgeRequestContext, ExternalItem, ExternalScope,
    ExternalVisibility, IntegrationProviderManifest, IntegrationProviderRegistry,
    IntegrationReasonCode, IssueSource, ProviderCategory, REGISTRY_VERSION, ResolvedCredential,
    SetupMethodKind,
};
use checklist_integration_github::{
    GITHUB_API_VERSION, GITHUB_DEFAULT_API_BASE_URL, GITHUB_PROVIDER_ID, GitHubAppCredential,
    GitHubAppManifestRequest, GitHubIssueSource, app_install_url, build_app_manifest,
    convert_app_manifest_code, github_manifest, manifest_registration_url, mint_app_jwt,
};
use ring::signature::{RSA_PKCS1_2048_8192_SHA256, UnparsedPublicKey};
use serde_json::Value;

use crate::fixtures;
use crate::server::{FakeGitHubServer, PAT_VALID};

pub(crate) fn default_ctx(unix_secs: i64) -> EdgeRequestContext {
    EdgeRequestContext {
        correlation_id: "test-gh-adapter".to_owned(),
        host: "api.github.com".to_owned(),
        observed_at: fixtures::fixed_time(unix_secs),
        max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
    }
}

pub(crate) fn sudoku_scope() -> ExternalScope {
    ExternalScope {
        canonical_id: "acme/sudoku".to_owned(),
        display_name: "acme/sudoku".to_owned(),
        visibility: ExternalVisibility::Public,
        host: "github.com".to_owned(),
        metadata: BTreeMap::new(),
    }
}

pub(crate) fn pat_cred() -> ResolvedCredential {
    ResolvedCredential::new(CredentialKind::FineGrainedPat, PAT_VALID, "api.github.com")
}

#[tokio::test]
async fn oauth_reports_repository_access_separately_from_pat_capabilities() {
    let server = FakeGitHubServer::start().await;
    let source = server.source();
    let ctx = default_ctx(1_798_281_000);
    let oauth = ResolvedCredential::new(CredentialKind::OauthToken, PAT_VALID, "api.github.com");
    let account = source.validate_credential(&ctx, &oauth).await.unwrap();
    assert_eq!(account.granted_scopes, ["repo", "read:org"]);
    assert!(
        account
            .permission_summary
            .contains("private repository contents")
    );
    let pat = source.validate_credential(&ctx, &pat_cred()).await.unwrap();
    assert_eq!(pat.granted_scopes, ["issues:write", "metadata:read"]);
}

pub(crate) async fn fetch_issue_101(
    source: &GitHubIssueSource,
    ctx: &EdgeRequestContext,
) -> ExternalItem {
    source
        .fetch_item_full(ctx, &pat_cred(), &sudoku_scope(), "101")
        .await
        .expect("fetch full issue 101")
}

#[test]
fn manifest_matches_contract_and_registers_cleanly() {
    let manifest = github_manifest();
    manifest.validate().expect("GitHub manifest validates");
    assert_eq!(manifest.id, GITHUB_PROVIDER_ID);
    assert!(manifest.setup_methods[0].inputs.is_empty());
    assert_eq!(manifest.registry_version, REGISTRY_VERSION);
    assert_eq!(manifest.category, ProviderCategory::CodeHost);
    assert_eq!(manifest.default_triage_name, "GitHub issues");
    assert_eq!(
        manifest.api_version_pin.header_name.as_deref(),
        Some("X-GitHub-Api-Version")
    );
    assert_eq!(manifest.api_version_pin.version_value, GITHUB_API_VERSION);
    assert_eq!(GITHUB_DEFAULT_API_BASE_URL, "https://api.github.com");
    let method_kinds: Vec<_> = manifest.setup_methods.iter().map(|m| m.kind).collect();
    assert_eq!(
        method_kinds,
        vec![
            SetupMethodKind::AppFlow,
            SetupMethodKind::Token,
            SetupMethodKind::VaultReference,
        ]
    );
    assert!(manifest.capabilities.conditional_etag);
    assert!(manifest.capabilities.close_not_planned);
    assert!(manifest.capabilities.reopen);
    assert!(!manifest.capabilities.webhook_nudge);
    assert_github_host_allowlist(&manifest);

    let prod_source = Arc::new(GitHubIssueSource::new().expect("default source"));
    let registry = IntegrationProviderRegistry::builder()
        .register_source(prod_source)
        .expect("register GitHub source")
        .build();
    assert!(registry.operational_source("github").is_ok());
}

fn assert_github_host_allowlist(manifest: &IntegrationProviderManifest) {
    for host in [
        "api.github.com",
        "github.com",
        "objects.githubusercontent.com",
        "user-images.githubusercontent.com",
        "private-user-images.githubusercontent.com",
    ] {
        assert!(manifest.host_allowed(host, None), "host {host} allowed");
    }
    assert!(!manifest.host_allowed("evil.example.net", None));
}

#[test]
fn app_manifest_builder_urls_and_rs256_jwt_cryptographic_verification() {
    let manifest = build_app_manifest(&GitHubAppManifestRequest {
        app_name: "Checklist".to_owned(),
        homepage_url: "https://github.com".to_owned(),
        redirect_url: "http://127.0.0.1:49201/callback/abc".to_owned(),
    })
    .expect("build manifest");
    assert_eq!(
        serde_json::to_value(&manifest).unwrap()["url"],
        "https://github.com"
    );
    assert!(!manifest.public);
    assert!(!manifest.hook_attributes.active);
    assert!(manifest.default_events.is_empty());
    assert_eq!(
        manifest
            .default_permissions
            .get("issues")
            .map(String::as_str),
        Some("write")
    );
    assert_eq!(
        manifest
            .default_permissions
            .get("metadata")
            .map(String::as_str),
        Some("read")
    );
    assert_eq!(
        manifest_registration_url(None).expect("personal url"),
        "https://github.com/settings/apps/new"
    );
    assert_eq!(
        manifest_registration_url(Some("acme")).expect("org url"),
        "https://github.com/organizations/acme/settings/apps/new"
    );
    assert_eq!(
        app_install_url("checklist-app"),
        "https://github.com/apps/checklist-app/installations/new"
    );

    let now = fixtures::fixed_time(1_798_280_000);
    for pem in [fixtures::test_pkcs1_pem(), fixtures::test_pkcs8_pem()] {
        let jwt = mint_app_jwt(778899, &pem, now).expect("mint RS256 JWT");
        verify_rs256_jwt(&jwt, "778899", now.unix_timestamp());
    }
}

fn verify_rs256_jwt(jwt: &str, expected_iss: &str, now_secs: i64) {
    let parts: Vec<&str> = jwt.split('.').collect();
    assert_eq!(parts.len(), 3);
    let signing_input = format!("{}.{}", parts[0], parts[1]);
    let sig = URL_SAFE_NO_PAD.decode(parts[2]).expect("decode sig");
    let pub_key =
        UnparsedPublicKey::new(&RSA_PKCS1_2048_8192_SHA256, fixtures::test_public_key_der());
    pub_key
        .verify(signing_input.as_bytes(), &sig)
        .expect("RS256 signature verifies");
    let header: Value =
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[0]).expect("hdr")).expect("json");
    let payload: Value =
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[1]).expect("pay")).expect("json");
    assert_eq!(header["alg"], "RS256");
    assert_eq!(payload["iss"], expected_iss);
    assert_eq!(payload["iat"], now_secs - 60);
    assert_eq!(payload["exp"], now_secs + 540);
}

#[tokio::test]
async fn app_manifest_conversion_token_caching_and_auto_renewal() {
    let server = FakeGitHubServer::start().await;
    let source = server.source();
    let ctx1 = default_ctx(1_798_281_000);
    let converted = convert_app_manifest_code(&source, &ctx1, "valid-manifest-code")
        .await
        .expect("convert manifest code");
    assert_eq!(converted.credential.app_id, 778899);
    assert_eq!(
        converted.install_url,
        "https://github.com/apps/checklist-app/installations/new"
    );
    assert!(format!("{:?}", converted.credential).contains("[REDACTED]"));

    let mut app_cred = converted.credential;
    app_cred.installation_id = Some(4455);
    let cred = ResolvedCredential::new(
        CredentialKind::GithubAppInstallation,
        serde_json::to_string(&app_cred).expect("json"),
        "api.github.com",
    );
    let account = source
        .validate_credential(&ctx1, &cred)
        .await
        .expect("validate app");
    assert!(account.account_display.contains("acme"));
    assert_eq!(server.state.app_token_mints().await, 1);

    let scopes = source
        .list_scopes(&ctx1, &cred, None, None, 10)
        .await
        .expect("list app scopes");
    assert_eq!(scopes.scopes.len(), 3);
    assert_eq!(server.state.app_token_mints().await, 1);

    server
        .state
        .set_app_token_expiry("2026-12-26T12:30:00Z")
        .await;
    let ctx_renew = default_ctx(1_798_284_550);
    let _ = source
        .list_scopes(&ctx_renew, &cred, Some("internal"), None, 10)
        .await
        .expect("renewed scope list");
    assert_eq!(server.state.app_token_mints().await, 2);
}

#[tokio::test]
async fn app_installation_missing_and_permission_missing_diagnostics() {
    let server = FakeGitHubServer::start().await;
    let source = server.source();
    let ctx = default_ctx(1_798_281_000);
    let app_cred = GitHubAppCredential {
        app_id: 778899,
        private_key_pem: fixtures::test_pkcs1_pem(),
        installation_id: None,
        app_slug: Some("checklist-app".to_owned()),
        account_login: None,
    };
    let discovery_cred = ResolvedCredential::new(
        CredentialKind::VaultReference,
        serde_json::to_string(&app_cred).expect("json"),
        "api.github.com",
    );
    server
        .state
        .set_installation_permissions(BTreeMap::from([("metadata".to_owned(), "read".to_owned())]))
        .await;
    let perm_err = source
        .validate_credential(&ctx, &discovery_cred)
        .await
        .unwrap_err();
    assert_eq!(
        perm_err.reason_code(),
        Some(IntegrationReasonCode::PermissionMissing)
    );
    assert_eq!(perm_err.missing_permissions(), &["issues:write"]);

    server.state.set_installation_installed(false).await;
    let inst_err = source
        .validate_credential(&ctx, &discovery_cred)
        .await
        .unwrap_err();
    assert_eq!(
        inst_err.reason_code(),
        Some(IntegrationReasonCode::InstallationMissing)
    );
}

fn app_cred_with_pem(installation_id: u64, pem: String) -> ResolvedCredential {
    let payload = GitHubAppCredential {
        app_id: 778899,
        private_key_pem: pem,
        installation_id: Some(installation_id),
        app_slug: Some("checklist-app".to_owned()),
        account_login: None,
    };
    ResolvedCredential::new(
        CredentialKind::GithubAppInstallation,
        serde_json::to_string(&payload).expect("serialize app cred"),
        "api.github.com",
    )
}

#[tokio::test]
async fn app_token_cache_rejects_wrong_private_key_for_same_installation() {
    let server = FakeGitHubServer::start().await;
    let source = server.source();
    let ctx = default_ctx(1_798_281_000);
    let valid_cred = app_cred_with_pem(4455, fixtures::test_pkcs1_pem());
    source
        .validate_credential(&ctx, &valid_cred)
        .await
        .expect("initial app validation caches token");
    assert_eq!(server.state.app_token_mints().await, 1);

    let bad_key_cred = app_cred_with_pem(4455, "not-a-valid-private-key".to_owned());
    let list_err = source
        .list_scopes(&ctx, &bad_key_cred, None, None, 10)
        .await
        .unwrap_err();
    assert_eq!(
        list_err.reason_code(),
        Some(IntegrationReasonCode::CredentialRejected)
    );
    let validate_err = source
        .validate_credential(&ctx, &bad_key_cred)
        .await
        .unwrap_err();
    assert_eq!(
        validate_err.reason_code(),
        Some(IntegrationReasonCode::CredentialRejected)
    );
    assert_eq!(server.state.app_token_mints().await, 1);
}

#[tokio::test]
async fn validate_credential_bypasses_cache_and_evicts_revoked_or_uninstalled_app() {
    let server = FakeGitHubServer::start().await;
    let source = server.source();
    let ctx = default_ctx(1_798_281_000);
    let cred = app_cred_with_pem(4455, fixtures::test_pkcs1_pem());
    source
        .validate_credential(&ctx, &cred)
        .await
        .expect("initial app validation succeeds");
    assert_eq!(server.state.app_token_mints().await, 1);

    server
        .state
        .set_installation_permissions(BTreeMap::from([("metadata".to_owned(), "read".to_owned())]))
        .await;
    let perm_err = source.validate_credential(&ctx, &cred).await.unwrap_err();
    assert_eq!(
        perm_err.reason_code(),
        Some(IntegrationReasonCode::PermissionMissing)
    );
    assert_eq!(perm_err.missing_permissions(), &["issues:write"]);

    server
        .state
        .set_installation_permissions(BTreeMap::from([
            ("issues".to_owned(), "write".to_owned()),
            ("metadata".to_owned(), "read".to_owned()),
        ]))
        .await;
    source
        .validate_credential(&ctx, &cred)
        .await
        .expect("restored permissions revalidate live");
    assert_eq!(server.state.app_token_mints().await, 2);

    server.state.set_installation_installed(false).await;
    let inst_err = source.validate_credential(&ctx, &cred).await.unwrap_err();
    assert_eq!(
        inst_err.reason_code(),
        Some(IntegrationReasonCode::InstallationMissing)
    );
    let scope_err = source
        .list_scopes(&ctx, &cred, None, None, 10)
        .await
        .unwrap_err();
    assert_eq!(
        scope_err.reason_code(),
        Some(IntegrationReasonCode::InstallationMissing)
    );
}
