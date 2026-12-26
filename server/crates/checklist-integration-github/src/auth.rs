//! GitHub App installation token caching, renewal and PAT credential resolution.

mod jwt;

use std::collections::BTreeMap;
use std::fmt;

use checklist_integration_core::{
    CredentialKind, EdgeRequestContext, ResolvedCredential, SourceError,
};
use reqwest::Method;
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

/// In-memory installation token cache with automatic expiry renewal.
#[derive(Default)]
pub(crate) struct TokenCache {
    entries: Mutex<BTreeMap<(u64, u64), CachedInstallationToken>>,
}

impl TokenCache {
    pub(crate) async fn get_fresh(
        &self,
        key: (u64, u64),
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

    async fn put(&self, key: (u64, u64), entry: CachedInstallationToken) {
        self.entries.lock().await.insert(key, entry);
    }

    pub(crate) async fn evict(&self, key: (u64, u64)) {
        self.entries.lock().await.remove(&key);
    }
}

pub(crate) struct ResolvedAuth {
    pub(crate) bearer_token: String,
    pub(crate) is_app_installation: bool,
    pub(crate) app_cache_key: Option<(u64, u64)>,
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
    if let Some(expires_at) = credential.expires_at
        && expires_at <= ctx.observed_at
    {
        return Err(SourceError::CredentialExpired {
            expired_at: Some(expires_at),
            message: "GitHub credential has expired".to_owned(),
        });
    }
    match credential.kind {
        CredentialKind::GithubAppInstallation => {
            let app_cred = parse_app_credential(credential.secret())?;
            resolve_app_auth(http, cache, ctx, &app_cred).await
        }
        CredentialKind::FineGrainedPat => Ok(resolve_pat_auth(credential)),
        CredentialKind::VaultReference => {
            if credential.secret().trim_start().starts_with('{') {
                let app_cred = parse_app_credential(credential.secret())?;
                resolve_app_auth(http, cache, ctx, &app_cred).await
            } else {
                Ok(resolve_pat_auth(credential))
            }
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

async fn resolve_app_auth(
    http: &GitHubHttpClient,
    cache: &TokenCache,
    ctx: &EdgeRequestContext,
    app_cred: &GitHubAppCredential,
) -> Result<ResolvedAuth, SourceError> {
    if let Some(inst_id) = app_cred.installation_id
        && let Some(fresh) = cache
            .get_fresh((app_cred.app_id, inst_id), ctx.observed_at)
            .await
    {
        return Ok(fresh);
    }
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
    let key = (app_cred.app_id, inst.id);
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

fn check_required_app_permissions(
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
