//! Personal grants may enumerate memberships. Installations only see installed repositories.

use checklist_integration_core::{
    ExternalScope, ExternalVisibility, ScopePage, SourceError, source::ScopeDiscovery,
};
use reqwest::Method;

use crate::http::{ApiRequest, GitHubHttpClient, NotFoundKind, parse_link_next_page};
use crate::intake::{self, IntakeCtx};
use crate::wire::GhUser;

use super::{GitHubIssueSource, installations};
use crate::auth::resolve_auth;
use checklist_integration_core::{EdgeRequestContext, ResolvedCredential};

pub(super) async fn legacy(
    source: &GitHubIssueSource,
    ctx: &EdgeRequestContext,
    credential: &ResolvedCredential,
    query: Option<&str>,
    cursor: Option<&str>,
    limit: u32,
) -> Result<ScopePage, SourceError> {
    if let Some(app) = installations::unbound(ctx, credential)? {
        return installations::legacy(source, ctx, app, query, cursor, limit).await;
    }
    let auth = resolve_auth(&source.http, &source.token_cache, ctx, credential).await?;
    intake::list_scopes(&source.intake_ctx(ctx, &auth), query, cursor, limit).await
}

pub(super) async fn fetch(
    source: &GitHubIssueSource,
    ctx: &EdgeRequestContext,
    credential: &ResolvedCredential,
    request: &ScopeDiscovery,
) -> Result<ScopePage, SourceError> {
    if let Some(app) = installations::unbound(ctx, credential)? {
        return installations::discover(source, ctx, app, request).await;
    }
    let auth = resolve_auth(&source.http, &source.token_cache, ctx, credential).await?;
    list(&source.intake_ctx(ctx, &auth), request).await
}

pub(super) async fn list(
    ic: &IntakeCtx<'_>,
    request: &ScopeDiscovery,
) -> Result<ScopePage, SourceError> {
    let cursor = request.cursor.as_deref();
    let limit = request.limit.clamp(1, 100);
    let repos = cursor.and_then(|c| c.strip_prefix("repos:"));
    let memberships = request.organization.is_none() && !ic.auth.is_app_installation;
    if memberships && repos.is_none() {
        match organizations(ic, intake::parse_page_cursor(cursor)?, limit).await {
            // Existing fine-grained tokens may only grant repository access.
            Err(SourceError::PermissionMissing { .. } | SourceError::ScopeNotFound { .. })
                if cursor.is_none() => {}
            other => return other,
        }
    }
    let mut page = intake::list_scopes(ic, None, repos.or(cursor), limit).await?;
    if memberships {
        page.next_cursor = page.next_cursor.map(|p| format!("repos:{p}"));
    }
    Ok(page)
}

async fn organizations(
    ic: &IntakeCtx<'_>,
    page: u32,
    limit: u32,
) -> Result<ScopePage, SourceError> {
    let response = ic
        .send(ApiRequest {
            method: Method::GET,
            path_and_query: format!("/user/orgs?per_page={limit}&page={page}"),
            bearer_token: None,
            if_none_match: None,
            json_body: None,
            not_found: NotFoundKind::Scope("organizations".into()),
        })
        .await?;
    let memberships: Vec<GhUser> = GitHubHttpClient::parse_json(&response.body)?;
    let scopes = memberships
        .into_iter()
        .map(|org| ExternalScope {
            canonical_id: org.login.to_ascii_lowercase(),
            display_name: org.login,
            host: ic.ctx.host.clone(),
            visibility: ExternalVisibility::Unknown,
            metadata: Default::default(),
        })
        .collect();
    let next =
        parse_link_next_page(&response.headers).map_or_else(|| "repos:1".into(), |p| p.to_string());
    Ok(ScopePage {
        scopes,
        has_more: true,
        next_cursor: Some(next),
    })
}
