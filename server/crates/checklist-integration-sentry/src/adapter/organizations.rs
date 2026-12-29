//! Resolve each slug on the current grant, through the control plane only.

use checklist_integration_core::{
    EdgeRequestContext, ExternalScope, ExternalVisibility, ResolvedCredential, ScopePage,
    SourceError,
};

use super::{SentryIssueSource, is_safe_slug};
use crate::api::SentryOrganization;
use crate::http::errors::ErrorContext;
use crate::http::headers::{parse_next_cursor, percent_encode};
use crate::manifest::SENTRY_DEFAULT_HOST;

pub(super) async fn page(
    source: &SentryIssueSource,
    ctx: &EdgeRequestContext,
    credential: &ResolvedCredential,
    cursor: Option<&str>,
    limit: u32,
) -> Result<ScopePage, SourceError> {
    let mut path = format!("/api/0/organizations/?per_page={}", limit.clamp(1, 100));
    if let Some(next) = cursor {
        path.push_str(&format!("&cursor={}", percent_encode(next)));
    }
    let response = source
        .http
        .get_json::<Vec<SentryOrganization>>(
            ctx,
            credential,
            SENTRY_DEFAULT_HOST,
            &path,
            ErrorContext::Credential {
                required_permission: "Organization: read",
            },
        )
        .await?;
    let next_cursor = parse_next_cursor(&response.headers);
    if next_cursor.is_some() && next_cursor.as_deref() == cursor {
        return Err(invalid_cursor());
    }
    let scopes: Vec<ExternalScope> = response
        .value
        .into_iter()
        .map(|org| scope(source, org))
        .collect::<Result<_, _>>()?;
    for org in &scopes {
        source
            .region_cache
            .insert(credential.secret(), &org.canonical_id, org.host.clone());
    }
    Ok(ScopePage {
        scopes,
        has_more: next_cursor.is_some(),
        next_cursor,
    })
}

fn scope(
    source: &SentryIssueSource,
    org: SentryOrganization,
) -> Result<ExternalScope, SourceError> {
    if !is_safe_slug(&org.slug) {
        return Err(SourceError::InvalidInput {
            field: "organization",
            message: "Invalid organization slug".into(),
        });
    }
    let host = match org
        .links
        .and_then(|links| links.region_url)
        .filter(|s| !s.trim().is_empty())
    {
        Some(url) => source.http.extract_validated_region_host(&url)?,
        None => SENTRY_DEFAULT_HOST.to_owned(),
    };
    let display_name = if org.name.trim().is_empty() {
        org.slug.clone()
    } else {
        org.name
    };
    Ok(ExternalScope {
        canonical_id: org.slug.to_ascii_lowercase(),
        display_name,
        host,
        visibility: ExternalVisibility::Private,
        metadata: Default::default(),
    })
}

pub(super) async fn find(
    source: &SentryIssueSource,
    ctx: &EdgeRequestContext,
    credential: &ResolvedCredential,
    slug: &str,
) -> Result<ExternalScope, SourceError> {
    let mut cursor = None;
    // Bound a lookup even if a provider cycles between pages. Never follow Link URLs.
    for _ in 0..32 {
        let orgs = page(source, ctx, credential, cursor.as_deref(), 100).await?;
        if let Some(org) = orgs
            .scopes
            .into_iter()
            .find(|org| org.canonical_id.eq_ignore_ascii_case(slug))
        {
            return Ok(org);
        }
        cursor = orgs.next_cursor;
        if cursor.is_none() {
            return Err(SourceError::ScopeNotFound {
                scope: slug.into(),
                message: "Organization is unavailable for this account".into(),
            });
        }
    }
    Err(invalid_cursor())
}

pub(super) fn invalid_cursor() -> SourceError {
    SourceError::InvalidInput {
        field: "cursor",
        message: "Restart Sentry scope discovery".into(),
    }
}
