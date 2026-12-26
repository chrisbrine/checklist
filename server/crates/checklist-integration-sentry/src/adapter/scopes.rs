//! Sentry organization project listing (`IssueSource::list_scopes`).

use std::collections::BTreeMap;

use serde_json::Value;

use checklist_integration_core::{
    EdgeRequestContext, ExternalScope, ExternalVisibility, ResolvedCredential, ScopePage,
    SourceError,
};

use crate::adapter::SentryIssueSource;
use crate::api::SentryProject;
use crate::http::errors::ErrorContext;
use crate::http::headers::{parse_next_cursor, percent_encode};

pub(super) async fn list_scopes(
    source: &SentryIssueSource,
    ctx: &EdgeRequestContext,
    credential: &ResolvedCredential,
    query: Option<&str>,
    cursor: Option<&str>,
    limit: u32,
) -> Result<ScopePage, SourceError> {
    let (org_slug, region_host) = resolve_org_and_region(source, ctx, credential).await?;
    let path = build_projects_path(&org_slug, query, cursor, limit);
    let resp = source
        .http
        .get_json::<Vec<SentryProject>>(
            ctx,
            credential,
            &region_host,
            &path,
            ErrorContext::Credential {
                required_permission: "Project: read",
            },
        )
        .await?;
    let next_cursor = parse_next_cursor(&resp.headers);
    let filter = query.map(|q| q.trim().to_ascii_lowercase());
    let scopes = resp
        .value
        .into_iter()
        .map(|project| map_project_scope(&org_slug, &region_host, project))
        .filter(|scope| matches_scope_query(scope, filter.as_deref()))
        .collect();
    Ok(ScopePage {
        scopes,
        has_more: next_cursor.is_some(),
        next_cursor,
    })
}

async fn resolve_org_and_region(
    source: &SentryIssueSource,
    ctx: &EdgeRequestContext,
    credential: &ResolvedCredential,
) -> Result<(String, String), SourceError> {
    if let Some(org_hint) = credential
        .account_hint
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let region_host = source
            .resolve_region_host(ctx, credential, None, org_hint)
            .await?;
        return Ok((org_hint.to_owned(), region_host));
    }
    let (org, region_host) = source.discover_org(ctx, credential, None).await?;
    Ok((org.slug, region_host))
}

fn build_projects_path(
    org_slug: &str,
    query: Option<&str>,
    cursor: Option<&str>,
    limit: u32,
) -> String {
    let mut params = vec![format!("per_page={}", limit.clamp(1, 100))];
    if let Some(q) = query.map(str::trim).filter(|q| !q.is_empty()) {
        params.push(format!("query={}", percent_encode(q)));
    }
    if let Some(c) = cursor.map(str::trim).filter(|c| !c.is_empty()) {
        params.push(format!("cursor={}", percent_encode(c)));
    }
    format!(
        "/api/0/organizations/{org_slug}/projects/?{}",
        params.join("&")
    )
}

fn map_project_scope(org_slug: &str, region_host: &str, project: SentryProject) -> ExternalScope {
    let project_slug = project.slug.trim().to_ascii_lowercase();
    let canonical_id = format!("{org_slug}/{project_slug}");
    let display_name = if project.name.trim().is_empty() {
        canonical_id.clone()
    } else {
        format!("{org_slug}/{}", project.name.trim())
    };
    let mut metadata = BTreeMap::new();
    metadata.insert("project_id".to_owned(), Value::String(project.id));
    metadata.insert("org_slug".to_owned(), Value::String(org_slug.to_owned()));
    metadata.insert("project_slug".to_owned(), Value::String(project_slug));
    metadata.insert(
        "region_host".to_owned(),
        Value::String(region_host.to_owned()),
    );
    if let Some(platform) = project.platform.filter(|p| !p.trim().is_empty()) {
        metadata.insert("platform".to_owned(), Value::String(platform));
    }
    ExternalScope {
        canonical_id,
        display_name,
        visibility: ExternalVisibility::Private,
        host: region_host.to_owned(),
        metadata,
    }
}

fn matches_scope_query(scope: &ExternalScope, filter: Option<&str>) -> bool {
    let Some(needle) = filter.filter(|q| !q.is_empty()) else {
        return true;
    };
    scope.canonical_id.to_ascii_lowercase().contains(needle)
        || scope.display_name.to_ascii_lowercase().contains(needle)
}
