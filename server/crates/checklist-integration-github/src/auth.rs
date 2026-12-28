//! GitHub App installation token caching, renewal and PAT credential resolution.

mod jwt;

use std::collections::BTreeMap;
use std::fmt;

use checklist_integration_core::{
    CredentialKind, EdgeRequestContext, ResolvedCredential, SourceError,
};
use reqwest::Method;
use ring::digest::{SHA256, digest};
use serde::{Deserialize, Serialize};
use time::{Duration, OffsetDateTime};
use tokio::sync::Mutex;

use crate::http::{ApiRequest, GitHubHttpClient, NotFoundKind};
use crate::wire::{GhAccessTokenResponse, parse_rfc3339};

pub use jwt::mint_app_jwt;

const TOKEN_RENEWAL_MARGIN_SECONDS: i64 = 120;

/// Serializable credential payload for a GitHub App installation (§7.1 #4).
#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct GitHubAppCredential {
    pub app_id: u64,
    pub private_key_pem: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installation_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_slug: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_login: Option<String>,
}

impl fmt::Debug for GitHubAppCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GitHubAppCredential")
            .field("app_id", &self.app_id)
            .field("private_key_pem", &"[REDACTED]")
            .field("installation_id", &self.installation_id)
            .field("app_slug", &self.app_slug)
            .field("account_login", &self.account_login)
            .finish()
    }
}

#[derive(Clone)]
struct CachedInstallationToken {
    token: String,
    expires_at: OffsetDateTime,
    permissions: BTreeMap<String, String>,
    account_login: Option<String>,
}

/// Cache key binding installation tokens to `(app_id, installation_id, sha256(private_key_pem))`.
pub(crate) type AppCacheKey = (u64, u64, [u8; 32]);

/// In-memory installation token cache with automatic expiry renewal.
#[derive(Default)]
pub(crate) struct TokenCache {
    entries: Mutex<BTreeMap<AppCacheKey, CachedInstallationToken>>,
}

impl TokenCache {
    pub(crate) async fn get_fresh(
        &self,
        key: AppCacheKey,
        now: OffsetDateTime,
    ) -> Option<ResolvedAuth> {
        let guard = self.entries.lock().await;
        let entry = guard.get(&key)?;
        if entry.expires_at <= now + Duration::seconds(TOKEN_RENEWAL_MARGIN_SECONDS) {
            return None;
        }
        Some(ResolvedAuth {
            bearer_token: entry.token.clone(),
            is_app_installation: true,
            app_cache_key: Some(key),
            account_display: entry
                .account_login
                .as_ref()
                .map(|login| format!("{login} (GitHub App)")),
            permissions: entry.permissions.clone(),
            expires_at: Some(entry.expires_at),
        })
    }

    async fn put(&self, key: AppCacheKey, entry: CachedInstallationToken) {
        self.entries.lock().await.insert(key, entry);
    }

    pub(crate) async fn evict(&self, key: AppCacheKey) {
        self.entries.lock().await.remove(&key);
    }

    pub(crate) async fn evict_on_auth_error<T>(
        &self,
        key: Option<AppCacheKey>,
        res: &Result<T, SourceError>,
    ) {
        if let Err(SourceError::CredentialRejected { .. } | SourceError::CredentialExpired { .. }) =
            res
            && let Some(cache_key) = key
        {
            self.evict(cache_key).await;
        }
    }
}

pub(crate) struct ResolvedAuth {
    pub(crate) bearer_token: String,
    pub(crate) is_app_installation: bool,
    pub(crate) app_cache_key: Option<AppCacheKey>,
    pub(crate) account_display: Option<String>,
    pub(crate) permissions: BTreeMap<String, String>,
    pub(crate) expires_at: Option<OffsetDateTime>,
}

pub(crate) async fn resolve_auth(
    http: &GitHubHttpClient,
    cache: &TokenCache,
    ctx: &EdgeRequestContext,
    credential: &ResolvedCredential,
) -> Result<ResolvedAuth, SourceError> {
    resolve_auth_inner(http, cache, ctx, credential, true).await
}

pub(crate) async fn resolve_auth_fresh(
    http: &GitHubHttpClient,
    cache: &TokenCache,
    ctx: &EdgeRequestContext,
    credential: &ResolvedCredential,
) -> Result<ResolvedAuth, SourceError> {
    resolve_auth_inner(http, cache, ctx, credential, false).await
}

async fn resolve_auth_inner(
    http: &GitHubHttpClient,
    cache: &TokenCache,
    ctx: &EdgeRequestContext,
    credential: &ResolvedCredential,
    use_cache: bool,
) -> Result<ResolvedAuth, SourceError> {
    match app(ctx, credential)? {
        Some(app) => resolve_app_auth(http, cache, ctx, &app, use_cache).await,
        None => Ok(resolve_pat_auth(credential)),
    }
}

pub(crate) fn app(
    ctx: &EdgeRequestContext,
    credential: &ResolvedCredential,
) -> Result<Option<GitHubAppCredential>, SourceError> {
    if credential.expires_at.is_some_and(|e| e <= ctx.observed_at) {
        return Err(SourceError::CredentialExpired {
            expired_at: credential.expires_at,
            message: "GitHub credential has expired".to_owned(),
        });
    }
    match credential.kind {
        CredentialKind::FineGrainedPat | CredentialKind::OauthToken => Ok(None),
        CredentialKind::VaultReference if !credential.secret().trim_start().starts_with('{') => {
            Ok(None)
        }
        CredentialKind::GithubAppInstallation | CredentialKind::VaultReference => {
            parse_app_credential(credential.secret()).map(Some)
        }
        other => Err(SourceError::InvalidInput {
            field: "credential.kind",
            message: format!("GitHub adapter does not support credential kind {other:?}"),
        }),
    }
}

fn resolve_pat_auth(credential: &ResolvedCredential) -> ResolvedAuth {
    ResolvedAuth {
        bearer_token: credential.secret().trim().to_owned(),
        is_app_installation: false,
        app_cache_key: None,
        account_display: credential.account_hint.clone(),
        permissions: BTreeMap::new(),
        expires_at: credential.expires_at,
    }
}

fn parse_app_credential(secret: &str) -> Result<GitHubAppCredential, SourceError> {
    serde_json::from_str(secret).map_err(|err| SourceError::CredentialRejected {
        message: format!("invalid GitHub App credential payload: {err}"),
    })
}

fn pem_fingerprint(private_key_pem: &str) -> [u8; 32] {
    let hash = digest(&SHA256, private_key_pem.as_bytes());
    let mut out = [0u8; 32];
    out.copy_from_slice(hash.as_ref());
    out
}

pub(crate) async fn resolve_app_auth(
    http: &GitHubHttpClient,
    cache: &TokenCache,
    ctx: &EdgeRequestContext,
    app_cred: &GitHubAppCredential,
    use_cache: bool,
) -> Result<ResolvedAuth, SourceError> {
    let key_fp = pem_fingerprint(&app_cred.private_key_pem);
    let requested_key = app_cred
        .installation_id
        .map(|inst_id| (app_cred.app_id, inst_id, key_fp));
    if use_cache
        && let Some(key) = requested_key
        && let Some(fresh) = cache.get_fresh(key, ctx.observed_at).await
    {
        return Ok(fresh);
    }
    let result = mint_and_cache_app_auth(http, cache, ctx, app_cred, key_fp).await;
    if result.is_err()
        && let Some(key) = requested_key
    {
        cache.evict(key).await;
    }
    result
}

async fn mint_and_cache_app_auth(
    http: &GitHubHttpClient,
    cache: &TokenCache,
    ctx: &EdgeRequestContext,
    app_cred: &GitHubAppCredential,
    key_fp: [u8; 32],
) -> Result<ResolvedAuth, SourceError> {
    let jwt_token = mint_app_jwt(app_cred.app_id, &app_cred.private_key_pem, ctx.observed_at)?;
    let inst = jwt::resolve_installation(http, ctx, app_cred, &jwt_token).await?;
    check_required_app_permissions(&inst.permissions)?;
    let token_resp = exchange_installation_token(http, ctx, inst.id, &jwt_token).await?;
    let effective_perms = if token_resp.permissions.is_empty() {
        inst.permissions
    } else {
        token_resp.permissions
    };
    check_required_app_permissions(&effective_perms)?;
    let expires_at = parse_rfc3339(&token_resp.expires_at, "expires_at")?;
    let key = (app_cred.app_id, inst.id, key_fp);
    cache
        .put(
            key,
            CachedInstallationToken {
                token: token_resp.token.clone(),
                expires_at,
                permissions: effective_perms.clone(),
                account_login: inst.account_login.clone(),
            },
        )
        .await;
    Ok(ResolvedAuth {
        bearer_token: token_resp.token,
        is_app_installation: true,
        app_cache_key: Some(key),
        account_display: inst
            .account_login
            .map(|login| format!("{login} (GitHub App)")),
        permissions: effective_perms,
        expires_at: Some(expires_at),
    })
}

async fn exchange_installation_token(
    http: &GitHubHttpClient,
    ctx: &EdgeRequestContext,
    installation_id: u64,
    jwt_token: &str,
) -> Result<GhAccessTokenResponse, SourceError> {
    let resp = http
        .send_api(
            ctx,
            ApiRequest {
                method: Method::POST,
                path_and_query: format!("/app/installations/{installation_id}/access_tokens"),
                bearer_token: Some(jwt_token),
                if_none_match: None,
                json_body: Some(b"{}".to_vec()),
                not_found: NotFoundKind::Installation,
            },
        )
        .await?;
    GitHubHttpClient::parse_json(&resp.body)
}

pub(crate) fn check_required_app_permissions(
    permissions: &BTreeMap<String, String>,
) -> Result<(), SourceError> {
    let mut missing = Vec::new();
    let issues_ok = permissions
        .get("issues")
        .is_some_and(|level| level.eq_ignore_ascii_case("write"));
    if !issues_ok {
        missing.push("issues:write".to_owned());
    }
    let metadata_ok = permissions.get("metadata").is_some_and(|level| {
        level.eq_ignore_ascii_case("read") || level.eq_ignore_ascii_case("write")
    });
    if !metadata_ok {
        missing.push("metadata:read".to_owned());
    }
    if missing.is_empty() {
        Ok(())
    } else {
        Err(SourceError::PermissionMissing {
            message: format!(
                "GitHub App lacks required permissions: {}",
                missing.join(", ")
            ),
            missing_permissions: missing,
        })
    }
}
