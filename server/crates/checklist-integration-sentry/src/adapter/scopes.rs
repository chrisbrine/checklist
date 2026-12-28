//! Sentry organization project listing (`IssueSource::list_scopes`).

use std::collections::BTreeMap;

use super::organizations::{self, invalid_cursor};
use checklist_integration_core::source::ScopeDiscovery;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use checklist_integration_core::{
    EdgeRequestContext, ExternalScope, ExternalVisibility, ResolvedCredential, ScopePage,
    SourceError,
};

use crate::adapter::SentryIssueSource;
use crate::api::SentryProject;
use crate::http::errors::ErrorContext;
use crate::http::headers::{parse_next_cursor, percent_encode};

#[derive(Default, Serialize, Deserialize)]
struct Position {
    org_cursor: Option<String>,
    project_cursor: Option<String>,
    target: Option<(String, String)>,
}

pub(super) async fn discover(
    source: &SentryIssueSource,
    ctx: &EdgeRequestContext,
    credential: &ResolvedCredential,
    request: &ScopeDiscovery,
) -> Result<ScopePage, SourceError> {
    let Some(id) = &request.organization else {
        return organizations::page(
            source,
            ctx,
            credential,
            request.cursor.as_deref(),
            request.limit,
        )
        .await;
    };
    let org = organizations::find(source, ctx, credential, id).await?;
    let position = decode(request.cursor.as_deref())?;
    projects(source, ctx, credential, org, position, request).await
}

/// Legacy callers walk every organization, one project page per request. Labels are never slugs.
pub(super) async fn list_scopes(
    source: &SentryIssueSource,
    ctx: &EdgeRequestContext,
    credential: &ResolvedCredential,
    query: Option<&str>,
    cursor: Option<&str>,
    limit: u32,
) -> Result<ScopePage, SourceError> {
    let position = decode(cursor)?;
    let orgs =
        organizations::page(source, ctx, credential, position.org_cursor.as_deref(), 1).await?;
    let org = orgs.scopes.into_iter().next().ok_or_else(invalid_cursor)?;
    let request = ScopeDiscovery {
        organization: None,
        query: query.map(str::to_owned),
        cursor: None,
        limit,
    };
    // Listing an account must not stop at a membership without project access.
    // An explicit choice still goes through discover() and returns the refusal.
    let mut result = match projects(source, ctx, credential, org, position, &request).await {
        Err(SourceError::PermissionMissing { .. }) if orgs.has_more => ScopePage {
            scopes: Vec::new(),
            has_more: false,
            next_cursor: None,
        },
        other => other?,
    };
    if !result.has_more && orgs.has_more {
        result.next_cursor = Some(encode(Position {
            org_cursor: orgs.next_cursor,
            ..Default::default()
        })?);
        result.has_more = true;
    }
    Ok(result)
}

fn decode(raw: Option<&str>) -> Result<Position, SourceError> {
    match raw {
        None => Ok(Position::default()),
        Some(s) if s.starts_with('{') => serde_json::from_str(s).map_err(|_| invalid_cursor()),
        Some(s) => Ok(Position {
            project_cursor: Some(s.into()),
            ..Default::default()
        }),
    }
}

fn encode(position: Position) -> Result<String, SourceError> {
    serde_json::to_string(&position).map_err(|_| invalid_cursor())
}

async fn projects(
    source: &SentryIssueSource,
    ctx: &EdgeRequestContext,
    credential: &ResolvedCredential,
    org: ExternalScope,
    position: Position,
    request: &ScopeDiscovery,
) -> Result<ScopePage, SourceError> {
    let target = (org.canonical_id, org.host);
    if position.target.as_ref().is_some_and(|pair| pair != &target) {
        return Err(invalid_cursor());
    }
    let (org_slug, region_host) = &target;
    let query = request.query.as_deref();
    let path = build_projects_path(
        org_slug,
        query,
        position.project_cursor.as_deref(),
        request.limit,
    );
    let resp = source
        .http
        .get_json::<Vec<SentryProject>>(
            ctx,
            credential,
            region_host,
            &path,
            ErrorContext::Credential {
                required_permission: "Project: read",
            },
        )
        .await?;
    let next = parse_next_cursor(&resp.headers);
    if next.is_some() && next == position.project_cursor {
        return Err(invalid_cursor());
    }
    let filter = query.map(|q| q.trim().to_ascii_lowercase());
    let scopes = resp
        .value
        .into_iter()
        .filter(|project| super::is_safe_slug(&project.slug))
        .map(|project| map_project_scope(org_slug, region_host, project))
        .filter(|scope| matches_scope_query(scope, filter.as_deref()))
        .collect();
    let next_cursor = next
        .map(|c| {
            encode(Position {
                org_cursor: position.org_cursor,
                project_cursor: Some(c),
                target: Some(target),
            })
        })
        .transpose()?;
    Ok(ScopePage {
        scopes,
        has_more: next_cursor.is_some(),
        next_cursor,
    })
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
