//! A GitHub App without an installation ID represents all of its authorized installations.
//! Resolve the owner on each scoped operation, then use the existing installation token path.

use super::GitHubIssueSource as Source;
use crate::auth::{self, GitHubAppCredential as App, ResolvedAuth, check_required_app_permissions};
use crate::http::{ApiRequest, GitHubHttpClient, NotFoundKind, parse_link_next_page};
use crate::intake;
use crate::mapping::parse_scope_owner_repo;
use crate::wire::GhInstallation;
use checklist_integration_core::{
    EdgeRequestContext, ExternalScope, ExternalVisibility, ResolvedCredential, ScopePage,
    SourceError, ValidatedAccount, source::ScopeDiscovery,
};
use reqwest::Method;

pub(super) fn unbound(
    ctx: &EdgeRequestContext,
    cred: &ResolvedCredential,
) -> Result<Option<App>, SourceError> {
    Ok(auth::app(ctx, cred)?.filter(|a| a.installation_id.is_none()))
}

async fn page(
    source: &Source,
    ctx: &EdgeRequestContext,
    app: &App,
    number: u32,
    limit: u32,
) -> Result<(Vec<GhInstallation>, Option<u32>), SourceError> {
    let key_fp = auth::pem_fingerprint(&app.private_key_pem);
    let jwt = source.token_cache.get_or_mint_jwt(
        app.app_id,
        key_fp,
        &app.private_key_pem,
        ctx.observed_at,
    )?;
    let response = source
        .http
        .send_api(
            ctx,
            ApiRequest {
                method: Method::GET,
                path_and_query: format!("/app/installations?per_page={limit}&page={number}"),
                bearer_token: Some(jwt.expose()),
                if_none_match: None,
                json_body: None,
                not_found: NotFoundKind::Installation,
            },
        )
        .await?;
    let next = parse_link_next_page(&response.headers);
    if next.is_some_and(|n| n <= number) {
        return Err(invalid_page());
    }
    let installs: Vec<GhInstallation> = GitHubHttpClient::parse_json(&response.body)?;
    for inst in &installs {
        if eligible(inst)
            && let Some(acct) = &inst.account
        {
            source
                .token_cache
                .put_installation_id(app.app_id, key_fp, &acct.login, inst.id);
        }
    }
    Ok((installs, next))
}

fn invalid_page() -> SourceError {
    SourceError::InvalidInput {
        field: "cursor",
        message: "Restart GitHub installation discovery".into(),
    }
}

fn eligible(inst: &GhInstallation) -> bool {
    inst.suspended_at.is_none()
        && inst.account.is_some()
        && check_required_app_permissions(&inst.permissions).is_ok()
}

pub(super) async fn validate(
    source: &Source,
    ctx: &EdgeRequestContext,
    app: &App,
) -> Result<ValidatedAccount, SourceError> {
    let mut number = 1;
    let mut refusal = SourceError::InstallationMissing {
        install_url: app.app_slug.as_deref().map(crate::app_install_url),
        message: "No active GitHub App installation".into(),
    };
    for _ in 0..32 {
        let (installs, next) = page(source, ctx, app, number, 100).await?;
        if installs.iter().any(eligible) {
            return Ok(ValidatedAccount {
                account_display: app.app_slug.clone().unwrap_or_else(|| "GitHub App".into()),
                host: ctx.host.clone(),
                resolved_api_host: None,
                expires_at: None,
                granted_scopes: vec!["issues:write".into(), "metadata:read".into()],
                missing_permissions: Vec::new(),
                permission_summary:
                    "GitHub App verified. Permissions are checked per installation.".into(),
            });
        }
        if let Some(inst) = installs.iter().find(|i| i.suspended_at.is_none())
            && let Err(error) = check_required_app_permissions(&inst.permissions)
        {
            refusal = error;
        }
        let Some(n) = next else { return Err(refusal) };
        number = n;
    }
    Err(invalid_page())
}

async fn select(
    source: &Source,
    ctx: &EdgeRequestContext,
    mut app: App,
    owner: &str,
) -> Result<ResolvedAuth, SourceError> {
    let key_fp = auth::pem_fingerprint(&app.private_key_pem);
    if let Some(cached_id) = source
        .token_cache
        .get_installation_id(app.app_id, key_fp, owner)
    {
        app.installation_id = Some(cached_id);
        let res = auth::resolve_app_auth(&source.http, &source.token_cache, ctx, &app, true).await;
        if auth::is_definitive_auth_error(&res) {
            source
                .token_cache
                .evict_installation_id(app.app_id, key_fp, owner);
        } else {
            return res;
        }
    }
    let mut number = 1;
    for _ in 0..32 {
        let (installs, next) = page(source, ctx, &app, number, 100).await?;
        if let Some(inst) = installs.into_iter().find(|i| {
            eligible(i)
                && i.account
                    .as_ref()
                    .is_some_and(|a| a.login.eq_ignore_ascii_case(owner))
        }) {
            source
                .token_cache
                .put_installation_id(app.app_id, key_fp, owner, inst.id);
            app.installation_id = Some(inst.id);
            return auth::resolve_app_auth(&source.http, &source.token_cache, ctx, &app, true)
                .await;
        }
        let Some(n) = next else {
            return Err(SourceError::ScopeNotFound {
                scope: owner.into(),
                message: "No authorized installation for owner".into(),
            });
        };
        number = n;
    }
    Err(invalid_page())
}

pub(super) async fn for_scope(
    source: &Source,
    ctx: &EdgeRequestContext,
    cred: &ResolvedCredential,
    scope: &ExternalScope,
) -> Result<ResolvedAuth, SourceError> {
    if let Some(app) = unbound(ctx, cred)? {
        return select(source, ctx, app, parse_scope_owner_repo(scope)?.0).await;
    }
    auth::resolve_auth(&source.http, &source.token_cache, ctx, cred).await
}

pub(super) async fn discover(
    source: &Source,
    ctx: &EdgeRequestContext,
    app: App,
    request: &ScopeDiscovery,
) -> Result<ScopePage, SourceError> {
    let cursor = request.cursor.as_deref();
    if let Some(owner) = &request.organization {
        let auth = select(source, ctx, app, owner).await?;
        return super::discovery::list(&source.intake_ctx(ctx, &auth), request).await;
    }
    let number = intake::parse_page_cursor(cursor)?;
    let (installs, next) = page(source, ctx, &app, number, request.limit.clamp(1, 100)).await?;
    let scopes = installs
        .into_iter()
        .filter(eligible)
        .filter_map(|i| i.account)
        .map(|account| ExternalScope {
            canonical_id: account.login.to_ascii_lowercase(),
            display_name: account.login,
            host: ctx.host.clone(),
            visibility: ExternalVisibility::Unknown,
            metadata: Default::default(),
        })
        .collect();
    Ok(ScopePage {
        scopes,
        next_cursor: next.map(|n| n.to_string()),
        has_more: next.is_some(),
    })
}

pub(super) async fn legacy(
    source: &Source,
    ctx: &EdgeRequestContext,
    mut app: App,
    query: Option<&str>,
    cursor: Option<&str>,
    limit: u32,
) -> Result<ScopePage, SourceError> {
    let (number, expected, repo_cursor) = match cursor {
        Some(raw) if raw.starts_with('[') => {
            serde_json::from_str::<(u32, Option<u64>, Option<String>)>(raw)
                .map_err(|_| invalid_page())?
        }
        _ => (1, None, cursor.map(str::to_owned)),
    };
    let (rows, next) = page(source, ctx, &app, number, 1).await?;
    let mut result = ScopePage {
        scopes: vec![],
        has_more: false,
        next_cursor: None,
    };
    let inst = rows.into_iter().find(eligible);
    let id = inst.as_ref().map(|i| i.id);
    if expected.is_some() && id != expected {
        return Err(invalid_page());
    }
    if let Some(install) = inst {
        app.installation_id = Some(install.id);
        let auth =
            auth::resolve_app_auth(&source.http, &source.token_cache, ctx, &app, true).await?;
        result = intake::list_scopes(
            &source.intake_ctx(ctx, &auth),
            query,
            repo_cursor.as_deref(),
            limit,
        )
        .await?;
    }
    result.next_cursor = match result.next_cursor {
        Some(c) => Some(serde_json::json!([number, id, c]).to_string()),
        None => next.map(|n| serde_json::json!([n, null, null]).to_string()),
    };
    result.has_more = result.next_cursor.is_some();
    Ok(result)
}
