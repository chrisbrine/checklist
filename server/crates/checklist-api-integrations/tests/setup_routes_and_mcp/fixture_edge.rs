//! In-memory fake provider registry and vault secret resolver for `CL-751` tests.

use std::collections::BTreeMap;
use std::net::{SocketAddr, TcpListener as StdTcpListener};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use axum_server::Handle;
use checklist_api_base::headers::bearer;
use checklist_domain::identity::Audience;
use checklist_integration_core::{
    ExternalItem, ExternalScope, ExternalVisibility, FakeCredentialBehavior, FakeIssueSource,
    FakeItemRecord, FakeSourceConfig, IntegrationProviderRegistry, NormalizedExternalState,
    SourceError, ValidatedAccount,
};
use checklist_integration_edge::{
    BridgeSecret, EdgeClientConfig, EdgeService, EdgeServiceParts, EgressConfig, EgressHttpClient,
    IntegrationEdgeClient, IntegrationKeyRing, RateLimitScheduler, SecretString, VaultFuture,
    VaultSecretResolver, serve_edge,
};
use checklist_integration_gitea::gitea_manifest;
use checklist_integration_github::github_manifest;
use checklist_integration_sentry::sentry_manifest;
use checklist_store_core::Identity;
use checklist_store_runtime::identity::IdentityService;
use serde_json::json;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

pub(crate) const VALID_GH_TOKEN: &str = "ghp_testValidToken0123456789abcdefghij";
pub(crate) const ROTATED_GH_TOKEN: &str = "ghp_testRotatedToken9876543210zyxwvuts";
pub(crate) const INSTALL_MISSING_TOKEN: &str = "ghs_testInstallMissing0123456789abcdef";
pub(crate) const EXPIRED_GH_TOKEN: &str = "ghp_testExpiredToken0123456789abcdefgh";
pub(crate) const MISSING_PERM_GH_TOKEN: &str = "ghp_testMissingPerm0123456789abcdefghi";
pub(crate) const VALID_GITEA_TOKEN: &str = "0123456789abcdef0123456789abcdef01234567";
pub(crate) const VALID_SENTRY_TOKEN: &str = "sntryu_testValidSentryToken0123456789abc";

struct MapVaultResolver(BTreeMap<String, String>);

impl VaultSecretResolver for MapVaultResolver {
    fn resolve_secret<'a>(
        &'a self,
        secret_name: &'a str,
        _correlation_id: &'a str,
    ) -> VaultFuture<'a, Result<SecretString, SourceError>> {
        let found = self.0.get(secret_name).cloned();
        Box::pin(async move {
            found
                .map(SecretString::new)
                .ok_or_else(|| SourceError::VaultUnavailable {
                    message: "vault secret not found".into(),
                })
        })
    }
}

pub(crate) fn build_test_vault() -> Arc<dyn VaultSecretResolver> {
    let mut map = BTreeMap::new();
    map.insert("CHECKLIST_GITHUB_PAT".into(), VALID_GH_TOKEN.into());
    map.insert("CHECKLIST_GITHUB_ROTATED".into(), ROTATED_GH_TOKEN.into());
    map.insert("CHECKLIST_GITHUB_EXPIRED".into(), EXPIRED_GH_TOKEN.into());
    map.insert(
        "CHECKLIST_GITHUB_MISSING_PERM".into(),
        MISSING_PERM_GH_TOKEN.into(),
    );
    map.insert("CHECKLIST_GITEA_PAT".into(), VALID_GITEA_TOKEN.into());
    map.insert("CHECKLIST_SENTRY_TOKEN".into(), VALID_SENTRY_TOKEN.into());
    Arc::new(MapVaultResolver(map))
}

pub(crate) fn build_fake_registry() -> Arc<IntegrationProviderRegistry> {
    let gh = FakeIssueSource::new(github_manifest(), github_fake_config());
    let gt = FakeIssueSource::new(gitea_manifest(), gitea_fake_config());
    let se = FakeIssueSource::new(sentry_manifest(), sentry_fake_config());
    Arc::new(
        IntegrationProviderRegistry::builder()
            .register_source(Arc::new(gh))
            .expect("register github")
            .register_source(Arc::new(gt))
            .expect("register gitea")
            .register_source(Arc::new(se))
            .expect("register sentry")
            .build(),
    )
}

fn github_fake_config() -> FakeSourceConfig {
    let mut cfg = FakeSourceConfig::default();
    seed_github_fake_credentials(&mut cfg);
    cfg.scopes = vec![
        make_scope(
            "acme/checklist",
            "api.github.com",
            ExternalVisibility::Private,
        ),
        make_scope(
            "acme/public-site",
            "api.github.com",
            ExternalVisibility::Public,
        ),
    ];
    cfg.items.insert(
        "acme/checklist".into(),
        vec![
            fake_item(
                "github",
                "api.github.com",
                "acme/checklist",
                "101",
                NormalizedExternalState::Open,
            ),
            fake_item(
                "github",
                "api.github.com",
                "acme/checklist",
                "102",
                NormalizedExternalState::Open,
            ),
            fake_item(
                "github",
                "api.github.com",
                "acme/checklist",
                "103",
                NormalizedExternalState::Closed,
            ),
        ],
    );
    cfg
}

fn seed_github_fake_credentials(cfg: &mut FakeSourceConfig) {
    cfg.credentials.insert(
        VALID_GH_TOKEN.into(),
        valid_account("chris-gh", "api.github.com"),
    );
    cfg.credentials.insert(
        ROTATED_GH_TOKEN.into(),
        valid_account("chris-gh-rotated", "api.github.com"),
    );
    cfg.credentials.insert(
        INSTALL_MISSING_TOKEN.into(),
        FakeCredentialBehavior::InstallationMissing {
            install_url: Some("https://github.com/apps/checklist-test/installations/new".into()),
            message: "install app on at least one repository".into(),
        },
    );
    cfg.credentials.insert(
        EXPIRED_GH_TOKEN.into(),
        FakeCredentialBehavior::Expired {
            expired_at: None,
            message: "token expired".into(),
        },
    );
    cfg.credentials.insert(
        MISSING_PERM_GH_TOKEN.into(),
        FakeCredentialBehavior::PermissionMissing {
            missing_permissions: vec!["issues:write".into()],
            message: "missing required issues:write permission".into(),
        },
    );
}

fn gitea_fake_config() -> FakeSourceConfig {
    let mut cfg = FakeSourceConfig::default();
    cfg.credentials.insert(
        VALID_GITEA_TOKEN.into(),
        valid_account("chris-gitea", "git.nalgrove.home.arpa"),
    );
    cfg.scopes = vec![make_scope(
        "chris/checklist",
        "git.nalgrove.home.arpa",
        ExternalVisibility::Private,
    )];
    cfg.items.insert(
        "chris/checklist".into(),
        vec![fake_item(
            "gitea",
            "git.nalgrove.home.arpa",
            "chris/checklist",
            "101",
            NormalizedExternalState::Open,
        )],
    );
    cfg
}

fn sentry_fake_config() -> FakeSourceConfig {
    let mut cfg = FakeSourceConfig::default();
    cfg.credentials.insert(
        VALID_SENTRY_TOKEN.into(),
        valid_account("chris-sentry", "sentry.io"),
    );
    cfg.scopes = vec![make_scope(
        "acme/checklist",
        "de.sentry.io",
        ExternalVisibility::Private,
    )];
    cfg.items.insert(
        "acme/checklist".into(),
        vec![fake_item(
            "sentry",
            "de.sentry.io",
            "acme/checklist",
            "101",
            NormalizedExternalState::Open,
        )],
    );
    cfg
}

fn valid_account(display: &str, host: &str) -> FakeCredentialBehavior {
    FakeCredentialBehavior::Valid {
        account: ValidatedAccount {
            account_display: display.into(),
            host: host.into(),
            resolved_api_host: None,
            granted_scopes: vec!["issues:read".into(), "issues:write".into()],
            missing_permissions: Vec::new(),
            permission_summary: "Issues read/write".into(),
            expires_at: None,
        },
    }
}

fn make_scope(id: &str, host: &str, visibility: ExternalVisibility) -> ExternalScope {
    ExternalScope {
        canonical_id: id.into(),
        display_name: id.into(),
        visibility,
        host: host.into(),
        metadata: BTreeMap::new(),
    }
}

fn fake_item(
    provider: &str,
    host: &str,
    scope: &str,
    ext_id: &str,
    state: NormalizedExternalState,
) -> FakeItemRecord {
    const TS: &str = "2026-12-25T00:00:00Z";
    let item: ExternalItem = serde_json::from_value(json!({
        "provider_id": provider,
        "host": host,
        "external_scope": scope,
        "external_id": ext_id,
        "external_key": format!("{scope}#{ext_id}"),
        "short_ref": format!("#{ext_id}"),
        "url": format!("https://{host}/{scope}/issues/{ext_id}"),
        "title": format!("Bug {ext_id}"),
        "body_markdown": "Steps to reproduce.",
        "normalized_state": state,
        "state_label": state.default_label(),
        "visibility": "private",
        "author": { "handle": "reporter", "is_bot": false },
        "labels": ["bug"],
        "created_at": TS,
        "updated_at": TS,
        "observed_at": TS,
    }))
    .expect("valid fake ExternalItem");
    FakeItemRecord {
        item,
        is_pull_request: false,
        deleted_or_transferred: false,
    }
}

pub(crate) async fn spawn_fake_edge(
    identity: Identity,
    registry: Arc<IntegrationProviderRegistry>,
) -> (Arc<IntegrationEdgeClient>, Handle<SocketAddr>) {
    let key_ring = IntegrationKeyRing::from_single_key(1, [0x42u8; 32]).unwrap();
    let bridge = BridgeSecret::from_bytes(b"cl751-bridge-secret-32-bytes-min!".to_vec()).unwrap();
    let rate_limiter = Arc::new(RateLimitScheduler::from_registry(&registry));
    let egress = Arc::new(EgressHttpClient::new(EgressConfig::default()).unwrap());
    let svc = Arc::new(
        EdgeService::new(EdgeServiceParts {
            server_id: identity.server_id,
            store_incarnation: identity.incarnation,
            key_ring,
            bridge_secret: bridge.clone(),
            registry,
            egress,
            rate_limiter,
            vault: Some(build_test_vault()),
            app_flow_exchangers: BTreeMap::new(),
            internal_ca_pem: None,
        })
        .unwrap(),
    );
    let listener = StdTcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = Handle::<SocketAddr>::new();
    let task_handle = handle.clone();
    tokio::spawn(async move {
        let _ = serve_edge(listener, None, svc, task_handle).await;
    });
    tokio::time::sleep(Duration::from_millis(25)).await;
    let mut cfg = EdgeClientConfig::new(format!("http://127.0.0.1:{}", addr.port()), bridge);
    cfg.connect_timeout = Duration::from_secs(5);
    cfg.request_timeout = Duration::from_secs(15);
    (Arc::new(IntegrationEdgeClient::new(cfg).unwrap()), handle)
}

pub(crate) async fn spawn_api_router(router: axum::Router) -> (String, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    tokio::time::sleep(Duration::from_millis(15)).await;
    (format!("http://127.0.0.1:{}", addr.port()), task)
}

pub(crate) fn command_admissions_router(identity: Arc<IdentityService>) -> Router {
    Router::new()
        .route("/v1/command-admissions", post(handle_mint_admission))
        .with_state(identity)
}

async fn handle_mint_admission(
    State(identity): State<Arc<IdentityService>>,
    headers: HeaderMap,
    Json(body): Json<serde_json::Value>,
) -> Response {
    if body != json!({}) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":{"code":"INVALID_INPUT"}})),
        )
            .into_response();
    }
    let Ok(token) = bearer(&headers) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error":{"code":"UNAUTHENTICATED"}})),
        )
            .into_response();
    };
    let aud = match token.split_once('.').map(|(a, _)| a) {
        Some("owner") => Audience::Owner,
        Some("agent") => Audience::Agent,
        Some("machine") => Audience::Machine,
        _ => {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({"error":{"code":"UNAUTHENTICATED"}})),
            )
                .into_response();
        }
    };
    match identity.mint(token, aud).await {
        Ok(adm) => (
            StatusCode::OK,
            Json(json!({"command_id": adm.command_id.as_uuid(), "command_admission": adm.proof()})),
        )
            .into_response(),
        Err(_) => (
            StatusCode::FORBIDDEN,
            Json(json!({"error":{"code":"FORBIDDEN"}})),
        )
            .into_response(),
    }
}
