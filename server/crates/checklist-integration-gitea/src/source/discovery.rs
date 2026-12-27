//! Gitea membership pages followed by authenticated repository pages, never global search.

use checklist_integration_core::{
    EdgeRequestContext, ExternalScope, ExternalVisibility, ResolvedCredential, ScopePage,
    SourceError, source::ScopeDiscovery,
};
use serde::Deserialize;

use crate::http::{GiteaRequest, GiteaTransport, MissingPolicy, compute_next_page};
use crate::intake::{list_gitea_scopes, parse_page_number};

#[derive(Deserialize)]
struct Organization {
    name: Option<String>,
    username: Option<String>,
}

pub(super) async fn list(
    transport: &GiteaTransport,
    ctx: &EdgeRequestContext,
    credential: &ResolvedCredential,
    request: &ScopeDiscovery,
) -> Result<ScopePage, SourceError> {
    let cursor = request.cursor.as_deref();
    let limit = request.limit.clamp(1, 50);
    let repo_page = cursor.and_then(|c| c.strip_prefix("repos:"));
    if request.organization.is_none() && repo_page.is_none() {
        let page = parse_page_number(cursor)?;
        match memberships(transport, ctx, credential, page, limit).await {
            // Repository-only credentials need not have read:organization.
            Err(SourceError::PermissionMissing { .. } | SourceError::ScopeNotFound { .. })
                if page == 1 => {}
            result => return result,
        }
    }
    let mut repos = list_gitea_scopes(
        transport,
        ctx,
        credential,
        None,
        repo_page.or(cursor),
        limit,
    )
    .await?;
    if request.organization.is_none() {
        repos.next_cursor = repos.next_cursor.map(|n| format!("repos:{n}"));
    }
    Ok(repos)
}

async fn memberships(
    transport: &GiteaTransport,
    ctx: &EdgeRequestContext,
    cred: &ResolvedCredential,
    page: u32,
    limit: u32,
) -> Result<ScopePage, SourceError> {
    let host = transport.resolve_host(ctx, cred)?;
    let path = format!("/user/orgs?limit={limit}&page={page}");
    let request = GiteaRequest::get(path, MissingPolicy::Scope("organizations".into()));
    let response = transport.send(ctx, cred, request).await?;
    let orgs: Vec<Organization> = GiteaTransport::decode_json_list(&response.body)?;
    let next = compute_next_page(&response.headers, page, limit, orgs.len());
    let scopes = orgs
        .into_iter()
        .filter_map(|org| org.name.or(org.username))
        .map(|name| ExternalScope {
            canonical_id: name.to_ascii_lowercase(),
            display_name: name,
            visibility: ExternalVisibility::Unknown,
            metadata: Default::default(),
            host: host.clone(),
        })
        .collect();
    Ok(ScopePage {
        scopes,
        next_cursor: Some(next.map_or_else(|| "repos:1".to_owned(), |n| n.to_string())),
        has_more: true,
    })
}
