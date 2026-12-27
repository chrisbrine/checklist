//! Unresolved Sentry issue listing, filtering, pagination and regression detection.

use std::collections::BTreeSet;

use serde_json::Value;
use time::OffsetDateTime;

use checklist_integration_core::{
    ChangedItemsPage, ChangedItemsRequest, EdgeRequestContext, ExternalItemSummary,
    LinkFilterConfig, NormalizedExternalState, ResolvedCredential, SourceError,
};

use crate::adapter::{SentryIssueSource, map_sentry_state, parse_scope_slugs};
use crate::api::{issue::SentryIssue, parse_timestamp};
use crate::http::errors::ErrorContext;
use crate::http::headers::{parse_next_cursor, percent_encode};

pub(super) async fn list_changed_items(
    source: &SentryIssueSource,
    ctx: &EdgeRequestContext,
    credential: &ResolvedCredential,
    request: ChangedItemsRequest<'_>,
) -> Result<ChangedItemsPage, SourceError> {
    let (org, project) = parse_scope_slugs(&request.scope.canonical_id)?;
    let region_host = source
        .resolve_region_host(ctx, credential, Some(&request.scope.host), &org)
        .await?;
    let path = build_issues_path(&org, &project, request);
    let resp = source
        .http
        .get_json::<Vec<SentryIssue>>(
            ctx,
            credential,
            &region_host,
            &path,
            ErrorContext::Scope {
                scope: &request.scope.canonical_id,
            },
        )
        .await?;
    let retrieved_ids = extract_id_set(request.filters, "retrieved_ids");
    let resolved_ids = extract_id_set(request.filters, "checklist_resolved_ids");
    let sctx = SummaryContext {
        source,
        region_host: &region_host,
        org: &org,
        observed_at: ctx.observed_at,
        effective_since: request.cursor.effective_since(),
        retrieved_ids: &retrieved_ids,
        resolved_ids: &resolved_ids,
    };
    let (items, high_water, stopped_early) = collect_issue_summaries(&sctx, resp.value);
    let next_cursor = if stopped_early {
        None
    } else {
        parse_next_cursor(&resp.headers)
    };
    Ok(ChangedItemsPage {
        items,
        has_more: next_cursor.is_some(),
        next_cursor,
        not_modified: false,
        etag: None,
        high_water_updated_at: high_water,
    })
}

fn build_issues_path(org: &str, project: &str, request: ChangedItemsRequest<'_>) -> String {
    let mut query_terms = Vec::new();
    if !request.filters.include_closed {
        query_terms.push("is:unresolved".to_owned());
    }
    if let Some(level_term) = build_level_query(&request.filters.levels) {
        query_terms.push(level_term);
    }
    let mut params = vec![
        "sort=date".to_owned(),
        format!("limit={}", request.limit.clamp(1, 100)),
    ];
    if !query_terms.is_empty() || request.filters.include_closed {
        params.push(format!("query={}", percent_encode(&query_terms.join(" "))));
    }
    for env in &request.filters.environments {
        let trimmed = env.trim();
        if !trimmed.is_empty() {
            params.push(format!("environment={}", percent_encode(trimmed)));
        }
    }
    if let Some(cursor) = request
        .cursor
        .opaque_cursor
        .as_deref()
        .map(str::trim)
        .filter(|c| !c.is_empty())
    {
        params.push(format!("cursor={}", percent_encode(cursor)));
    }
    format!(
        "/api/0/projects/{org}/{project}/issues/?{}",
        params.join("&")
    )
}

fn build_level_query(levels: &[String]) -> Option<String> {
    let cleaned: Vec<&str> = levels
        .iter()
        .map(String::as_str)
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    match cleaned.as_slice() {
        [] => None,
        [single] => Some(format!("level:{single}")),
        many => Some(format!("level:[{}]", many.join(","))),
    }
}

struct SummaryContext<'a> {
    source: &'a SentryIssueSource,
    region_host: &'a str,
    org: &'a str,
    observed_at: OffsetDateTime,
    effective_since: Option<OffsetDateTime>,
    retrieved_ids: &'a BTreeSet<String>,
    resolved_ids: &'a BTreeSet<String>,
}

struct SummaryMeta {
    normalized_state: NormalizedExternalState,
    state_label: String,
    created_at: OffsetDateTime,
    updated_at: OffsetDateTime,
    regression_of_resolved: bool,
}

fn collect_issue_summaries(
    sctx: &SummaryContext<'_>,
    issues: Vec<SentryIssue>,
) -> (Vec<ExternalItemSummary>, Option<OffsetDateTime>, bool) {
    let mut items = Vec::with_capacity(issues.len());
    let mut high_water: Option<OffsetDateTime> = None;
    let mut stopped_early = false;
    for issue in issues {
        let created_at = parse_timestamp(issue.first_seen.as_deref(), sctx.observed_at);
        let updated_at = parse_timestamp(issue.last_seen.as_deref(), created_at);
        let (normalized_state, state_label) =
            map_sentry_state(&issue.status, &sctx.source.manifest);
        let regression_of_resolved = normalized_state == NormalizedExternalState::Open
            && (issue.is_native_regression() || sctx.resolved_ids.contains(&issue.id));
        if !regression_of_resolved && should_stop_before(&issue.id, updated_at, sctx) {
            stopped_early = true;
            break;
        }
        high_water = Some(high_water.map_or(updated_at, |cur| cur.max(updated_at)));
        let meta = SummaryMeta {
            normalized_state,
            state_label,
            created_at,
            updated_at,
            regression_of_resolved,
        };
        items.push(build_summary(sctx, issue, meta));
    }
    (items, high_water, stopped_early)
}

fn should_stop_before(
    external_id: &str,
    updated_at: OffsetDateTime,
    sctx: &SummaryContext<'_>,
) -> bool {
    sctx.retrieved_ids.contains(external_id)
        || sctx
            .effective_since
            .is_some_and(|cutoff| updated_at < cutoff)
}

fn build_summary(
    sctx: &SummaryContext<'_>,
    issue: SentryIssue,
    meta: SummaryMeta,
) -> ExternalItemSummary {
    let short_ref = if issue.short_id.trim().is_empty() {
        issue.id.clone()
    } else {
        issue.short_id.clone()
    };
    let url = issue
        .permalink
        .filter(|u| !u.trim().is_empty())
        .unwrap_or_else(|| {
            format!(
                "https://{}/organizations/{}/issues/{}/",
                sctx.region_host, sctx.org, issue.id
            )
        });
    ExternalItemSummary {
        external_id: issue.id,
        external_key: short_ref.clone(),
        short_ref,
        url,
        title: issue.title,
        normalized_state: meta.normalized_state,
        state_label: meta.state_label,
        created_at: meta.created_at,
        updated_at: meta.updated_at,
        regression_of_resolved: meta.regression_of_resolved,
    }
}

fn extract_id_set(filters: &LinkFilterConfig, key: &str) -> BTreeSet<String> {
    filters
        .extra
        .get(key)
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default()
}
