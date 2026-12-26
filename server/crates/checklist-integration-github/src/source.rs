//! `GitHubIssueSource` implementing `checklist_integration_core::IssueSource`.

use checklist_integration_core::{
    AttachmentDownloadRequest, AttachmentSink, ChangedItemsPage, ChangedItemsRequest,
    DownloadedAttachment, EdgeRequestContext, ExternalAction, ExternalActionReceipt, ExternalItem,
    ExternalScope, IntegrationProviderManifest, IssueSource, LinkMappingConfig, MappedDraftFields,
    ResolvedCredential, ScopePage, SourceError, SourceFuture, ValidatedAccount,
};
use reqwest::Method;

use crate::actions::apply_github_action;
use crate::app_manifest::{GitHubAppConversionResult, app_install_url};
use crate::attachments::download_attachment;
use crate::auth::{GitHubAppCredential, ResolvedAuth, TokenCache, resolve_auth};
use crate::http::{ApiRequest, GitHubHttpClient, NotFoundKind, parse_github_expiration_header};
use crate::intake::{self, IntakeCtx};
use crate::manifest::{GITHUB_DEFAULT_API_BASE_URL, github_manifest};
use crate::mapping::map_github_item_to_draft;
use crate::wire::{GhAppConversionResponse, GhUser};

const DEFAULT_CONNECT_TIMEOUT_SECS: u64 = 10;
const DEFAULT_REQUEST_TIMEOUT_SECS: u64 = 30;

/// Transport configuration for `GitHubIssueSource` (defaults to `https://api.github.com`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GitHubClientConfig {
    pub api_base_url: String,
    pub attachment_base_url: Option<String>,
    pub connect_timeout_secs: u64,
    pub request_timeout_secs: u64,
}

impl Default for GitHubClientConfig {
    fn default() -> Self {
        Self {
            api_base_url: GITHUB_DEFAULT_API_BASE_URL.to_owned(),
            attachment_base_url: None,
            connect_timeout_secs: DEFAULT_CONNECT_TIMEOUT_SECS,
            request_timeout_secs: DEFAULT_REQUEST_TIMEOUT_SECS,
        }
    }
}

/// GitHub REST API v2022-11-28 provider implementing `IssueSource`.
pub struct GitHubIssueSource {
    http: GitHubHttpClient,
    token_cache: TokenCache,
}

/// Exchange a GitHub App manifest callback `code` for App credentials and install URL (§7.1 #4).
pub async fn convert_app_manifest_code(
    source: &GitHubIssueSource,
    ctx: &EdgeRequestContext,
    code: &str,
) -> Result<GitHubAppConversionResult, SourceError> {
    let trimmed = code.trim();
    let valid_code = !trimmed.is_empty()
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if !valid_code {
        return Err(SourceError::InvalidInput {
            field: "code",
            message: "invalid GitHub App manifest conversion code".to_owned(),
        });
    }
    let resp = source
        .http
        .send_api(
            ctx,
            ApiRequest {
                method: Method::POST,
                path_and_query: format!("/app-manifests/{trimmed}/conversions"),
                bearer_token: None,
                if_none_match: None,
                json_body: Some(b"{}".to_vec()),
                not_found: NotFoundKind::Installation,
            },
        )
        .await?;
    let converted: GhAppConversionResponse = GitHubHttpClient::parse_json(&resp.body)?;
    let install_url = app_install_url(&converted.slug);
    let credential = GitHubAppCredential {
        app_id: converted.id,
        private_key_pem: converted.pem,
        installation_id: None,
        app_slug: Some(converted.slug.clone()),
        account_login: None,
    };
    Ok(GitHubAppConversionResult {
        credential,
        app_slug: converted.slug,
        app_name: converted.name,
        install_url,
        html_url: converted.html_url,
    })
}

impl GitHubIssueSource {
    /// Construct a production `GitHubIssueSource` targeting `https://api.github.com`.
    pub fn new() -> Result<Self, SourceError> {
        Self::with_config(GitHubClientConfig::default())
    }

    /// Construct a `GitHubIssueSource` with custom transport configuration.
    pub fn with_config(config: GitHubClientConfig) -> Result<Self, SourceError> {
        let manifest = github_manifest();
        let http = GitHubHttpClient::new(
            config.api_base_url,
            config.attachment_base_url,
            config.connect_timeout_secs,
            config.request_timeout_secs,
            manifest,
        )?;
        Ok(Self {
            http,
            token_cache: TokenCache::default(),
        })
    }

    async fn validate_credential_impl(
        &self,
        ctx: &EdgeRequestContext,
        credential: &ResolvedCredential,
    ) -> Result<ValidatedAccount, SourceError> {
        if credential.kind == checklist_integration_core::CredentialKind::GithubAppInstallation
            && let Some(code) = credential.secret().trim().strip_prefix("manifest_code:")
        {
            let converted = convert_app_manifest_code(self, ctx, code).await?;
            return Err(SourceError::InstallationMissing {
                install_url: Some(converted.install_url),
                message: format!(
                    "GitHub App '{}' created; install it on repositories to continue setup",
                    converted.app_name
                ),
            });
        }
        let auth = resolve_auth(&self.http, &self.token_cache, ctx, credential).await?;
        if auth.is_app_installation {
            return Ok(build_app_validated_account(auth, ctx));
        }
        self.validate_pat_account(ctx, &auth).await
    }

    async fn validate_pat_account(
        &self,
        ctx: &EdgeRequestContext,
        auth: &ResolvedAuth,
    ) -> Result<ValidatedAccount, SourceError> {
        let ic = self.intake_ctx(ctx, auth);
        let user_resp = ic
            .send(ApiRequest {
                method: Method::GET,
                path_and_query: "/user".to_owned(),
                bearer_token: None,
                if_none_match: None,
                json_body: None,
                not_found: NotFoundKind::Scope("user".to_owned()),
            })
            .await?;
        let header_expiry = parse_github_expiration_header(&user_resp.headers).or(auth.expires_at);
        if let Some(exp) = header_expiry
            && exp <= ctx.observed_at
        {
            return Err(SourceError::CredentialExpired {
                expired_at: Some(exp),
                message: "GitHub personal access token has expired".to_owned(),
            });
        }
        let user: GhUser = GitHubHttpClient::parse_json(&user_resp.body)?;
        let _repos = ic
            .send(ApiRequest {
                method: Method::GET,
                path_and_query: "/user/repos?per_page=1&sort=updated".to_owned(),
                bearer_token: None,
                if_none_match: None,
                json_body: None,
                not_found: NotFoundKind::Scope("repositories".to_owned()),
            })
            .await?;
        Ok(ValidatedAccount {
            account_display: format!("@{}", user.login),
            host: ctx.host.clone(),
            resolved_api_host: Some(ctx.host.clone()),
            granted_scopes: vec!["issues:write".to_owned(), "metadata:read".to_owned()],
            missing_permissions: Vec::new(),
            permission_summary:
                "Fine-grained token verified. Comments appear under your own account.".to_owned(),
            expires_at: header_expiry,
        })
    }

    fn intake_ctx<'a>(
        &'a self,
        ctx: &'a EdgeRequestContext,
        auth: &'a ResolvedAuth,
    ) -> IntakeCtx<'a> {
        IntakeCtx {
            http: &self.http,
            cache: &self.token_cache,
            ctx,
            auth,
        }
    }
}

impl IssueSource for GitHubIssueSource {
    fn manifest(&self) -> &IntegrationProviderManifest {
        &self.http.manifest
    }

    fn validate_credential<'a>(
        &'a self,
        ctx: &'a EdgeRequestContext,
        credential: &'a ResolvedCredential,
    ) -> SourceFuture<'a, Result<ValidatedAccount, SourceError>> {
        Box::pin(self.validate_credential_impl(ctx, credential))
    }

    fn list_scopes<'a>(
        &'a self,
        ctx: &'a EdgeRequestContext,
        credential: &'a ResolvedCredential,
        query: Option<&'a str>,
        cursor: Option<&'a str>,
        limit: u32,
    ) -> SourceFuture<'a, Result<ScopePage, SourceError>> {
        Box::pin(async move {
            let auth = resolve_auth(&self.http, &self.token_cache, ctx, credential).await?;
            let ic = self.intake_ctx(ctx, &auth);
            intake::list_scopes(&ic, query, cursor, limit).await
        })
    }

    fn list_changed_items<'a>(
        &'a self,
        ctx: &'a EdgeRequestContext,
        credential: &'a ResolvedCredential,
        request: ChangedItemsRequest<'a>,
    ) -> SourceFuture<'a, Result<ChangedItemsPage, SourceError>> {
        Box::pin(async move {
            let auth = resolve_auth(&self.http, &self.token_cache, ctx, credential).await?;
            let ic = self.intake_ctx(ctx, &auth);
            intake::list_changed_items(&ic, request).await
        })
    }

    fn fetch_item_full<'a>(
        &'a self,
        ctx: &'a EdgeRequestContext,
        credential: &'a ResolvedCredential,
        scope: &'a ExternalScope,
        external_id: &'a str,
    ) -> SourceFuture<'a, Result<ExternalItem, SourceError>> {
        Box::pin(async move {
            let auth = resolve_auth(&self.http, &self.token_cache, ctx, credential).await?;
            let ic = self.intake_ctx(ctx, &auth);
            intake::fetch_item_full(&ic, scope, external_id).await
        })
    }

    fn download_attachment<'a>(
        &'a self,
        ctx: &'a EdgeRequestContext,
        credential: &'a ResolvedCredential,
        request: AttachmentDownloadRequest<'a>,
        sink: &'a mut dyn AttachmentSink,
    ) -> SourceFuture<'a, Result<DownloadedAttachment, SourceError>> {
        Box::pin(async move {
            let auth = resolve_auth(&self.http, &self.token_cache, ctx, credential).await?;
            download_attachment(&self.http, &auth.bearer_token, request, sink).await
        })
    }

    fn apply_action<'a>(
        &'a self,
        ctx: &'a EdgeRequestContext,
        credential: &'a ResolvedCredential,
        scope: &'a ExternalScope,
        external_id: &'a str,
        action: &'a ExternalAction,
    ) -> SourceFuture<'a, Result<ExternalActionReceipt, SourceError>> {
        Box::pin(async move {
            let auth = resolve_auth(&self.http, &self.token_cache, ctx, credential).await?;
            apply_github_action(
                &self.http,
                &auth.bearer_token,
                ctx,
                scope,
                external_id,
                action,
            )
            .await
        })
    }

    fn map_item_to_draft(
        &self,
        item: &ExternalItem,
        link: &LinkMappingConfig,
    ) -> MappedDraftFields {
        map_github_item_to_draft(item, link)
    }
}

fn build_app_validated_account(auth: ResolvedAuth, ctx: &EdgeRequestContext) -> ValidatedAccount {
    let granted_scopes = auth
        .permissions
        .into_iter()
        .map(|(name, level)| format!("{name}:{level}"))
        .collect();
    ValidatedAccount {
        account_display: auth
            .account_display
            .unwrap_or_else(|| "Checklist GitHub App".to_owned()),
        host: ctx.host.clone(),
        resolved_api_host: Some(ctx.host.clone()),
        granted_scopes,
        missing_permissions: Vec::new(),
        permission_summary:
            "GitHub App installation verified. Comments appear as the Checklist app.".to_owned(),
        expires_at: auth.expires_at,
    }
}
