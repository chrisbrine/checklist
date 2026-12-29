//! Full Sentry issue fetch: issue metadata, latest + recommended events, comments and attachments.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use checklist_integration_core::{
    EdgeRequestContext, ExternalComment, ExternalItem, ExternalScope, ResolvedCredential,
    SourceError,
};

use crate::adapter::assemble::{AssembleArgs, assemble_item, map_comment};
use crate::adapter::attachments::fetch_event_attachments;
use crate::adapter::{SentryIssueSource, is_safe_slug, parse_scope_slugs};
use crate::api::event::SentryEvent;
use crate::api::issue::{SentryComment, SentryIssue};
use crate::http::errors::ErrorContext;

pub(super) struct IssueTarget<'a> {
    pub(super) region_host: &'a str,
    pub(super) org: &'a str,
    pub(super) project: &'a str,
    pub(super) external_id: &'a str,
}

pub(super) async fn fetch_item_full(
    source: &SentryIssueSource,
    ctx: &EdgeRequestContext,
    credential: &ResolvedCredential,
    scope: &ExternalScope,
    external_id: &str,
) -> Result<ExternalItem, SourceError> {
    let (org, project) = parse_scope_slugs(&scope.canonical_id)?;
    if !is_safe_slug(external_id) {
        return Err(SourceError::InvalidInput {
            field: "external_id",
            message: format!("invalid Sentry issue id '{external_id}'"),
        });
    }
    let region_host = source
        .resolve_region_host(ctx, credential, Some(&scope.host), &org)
        .await?;
    let target = IssueTarget {
        region_host: &region_host,
        org: &org,
        project: &project,
        external_id,
    };
    let res = fetch_details(source, ctx, credential, scope, &target).await;
    source.evict_region_on_error(credential, &org, &res);
    res
}

async fn fetch_details(
    source: &SentryIssueSource,
    ctx: &EdgeRequestContext,
    credential: &ResolvedCredential,
    scope: &ExternalScope,
    target: &IssueTarget<'_>,
) -> Result<ExternalItem, SourceError> {
    let issue_resp = fetch_issue_detail(source, ctx, credential, target)
        .await
        .inspect_err(|e| audit_failure("sentry_issue", e))?;
    let latest = fetch_optional_event(source, ctx, credential, target, "latest")
        .await
        .inspect_err(|e| audit_failure("sentry_latest", e))?;
    let recommended = fetch_optional_event(source, ctx, credential, target, "recommended")
        .await
        .inspect_err(|e| audit_failure("sentry_recommended", e))?;
    let (comments, comments_raw) = if issue_resp.value.num_comments == Some(0) {
        (Vec::new(), json!([]))
    } else {
        fetch_issue_comments(source, ctx, credential, target)
            .await
            .inspect_err(|e| audit_failure("sentry_comments", e))?
    };
    let (latest_ev, latest_raw) = unzip_opt(latest);
    let (rec_ev, rec_raw) = unzip_opt(recommended);
    let mut raw_payloads = init_raw_payloads(issue_resp.raw, latest_raw, rec_raw, comments_raw);
    let event_ids = collect_event_ids(rec_ev.as_ref(), latest_ev.as_ref());
    let attachments = fetch_event_attachments(
        source,
        ctx,
        credential,
        target,
        &event_ids,
        &mut raw_payloads,
    )
    .await
    .inspect_err(|e| audit_failure("sentry_attachments", e))?;
    Ok(assemble_item(AssembleArgs {
        source,
        scope,
        target,
        observed_at: ctx.observed_at,
        issue: issue_resp.value,
        recommended: rec_ev.as_ref(),
        latest: latest_ev.as_ref(),
        comments,
        attachments,
        raw_payloads,
    }))
}

fn unzip_opt<A, B>(pair: Option<(A, B)>) -> (Option<A>, Option<B>) {
    match pair {
        Some((a, b)) => (Some(a), Some(b)),
        None => (None, None),
    }
}

// Keep upstream text, URLs, identifiers and response data outside the audit log.
fn audit_failure(operation: &'static str, error: &SourceError) {
    if let SourceError::ProviderUnreachable { status, message } = error {
        let reason_code = if message.starts_with("unexpected Sentry JSON shape:") {
            "unexpected_shape"
        } else if message.starts_with("invalid JSON from Sentry:") {
            "invalid_json"
        } else {
            "provider_unreachable"
        };
        tracing::warn!(target: "checklist_integration_edge::audit",
            route = "execute", operation, provider_id = "sentry", status = *status,
            reason_code, "edge_event");
    }
}

async fn fetch_issue_detail(
    source: &SentryIssueSource,
    ctx: &EdgeRequestContext,
    credential: &ResolvedCredential,
    target: &IssueTarget<'_>,
) -> Result<crate::http::JsonResponse<SentryIssue>, SourceError> {
    let path = format!(
        "/api/0/organizations/{}/issues/{}/",
        target.org, target.external_id
    );
    source
        .http
        .get_json_with_raw::<SentryIssue>(
            ctx,
            credential,
            target.region_host,
            &path,
            ErrorContext::Item {
                external_id: target.external_id,
            },
        )
        .await
}

fn init_raw_payloads(
    issue_raw: Value,
    latest_raw: Option<Value>,
    recommended_raw: Option<Value>,
    comments_raw: Value,
) -> BTreeMap<String, Value> {
    let mut raw = BTreeMap::new();
    raw.insert("issue".to_owned(), issue_raw);
    if let Some(val) = latest_raw {
        raw.insert("latest_event".to_owned(), val);
    }
    if let Some(val) = recommended_raw {
        raw.insert("recommended_event".to_owned(), val);
    }
    raw.insert("comments".to_owned(), comments_raw);
    raw
}

async fn fetch_optional_event(
    source: &SentryIssueSource,
    ctx: &EdgeRequestContext,
    credential: &ResolvedCredential,
    target: &IssueTarget<'_>,
    selector: &str,
) -> Result<Option<(SentryEvent, Value)>, SourceError> {
    let path = format!(
        "/api/0/organizations/{}/issues/{}/events/{selector}/",
        target.org, target.external_id
    );
    match source
        .http
        .get_json_with_raw::<SentryEvent>(
            ctx,
            credential,
            target.region_host,
            &path,
            ErrorContext::Item {
                external_id: target.external_id,
            },
        )
        .await
    {
        Ok(resp) => Ok(Some((resp.value, resp.raw))),
        Err(SourceError::ItemDeletedOrTransferred { .. }) => Ok(None),
        Err(err) => Err(err),
    }
}

async fn fetch_issue_comments(
    source: &SentryIssueSource,
    ctx: &EdgeRequestContext,
    credential: &ResolvedCredential,
    target: &IssueTarget<'_>,
) -> Result<(Vec<ExternalComment>, Value), SourceError> {
    let path = format!(
        "/api/0/organizations/{}/issues/{}/comments/",
        target.org, target.external_id
    );
    match source
        .http
        .get_json_with_raw::<Vec<SentryComment>>(
            ctx,
            credential,
            target.region_host,
            &path,
            ErrorContext::Item {
                external_id: target.external_id,
            },
        )
        .await
    {
        Ok(resp) => {
            let comments = resp
                .value
                .into_iter()
                .map(|c| map_comment(c, ctx.observed_at))
                .collect();
            Ok((comments, resp.raw))
        }
        Err(SourceError::ItemDeletedOrTransferred { .. }) => Ok((Vec::new(), json!([]))),
        Err(err) => Err(err),
    }
}

fn collect_event_ids(
    recommended: Option<&SentryEvent>,
    latest: Option<&SentryEvent>,
) -> Vec<String> {
    let mut ids = Vec::new();
    for event in [recommended, latest].into_iter().flatten() {
        if let Some(id) = event.canonical_id()
            && is_safe_slug(id)
            && !ids.iter().any(|existing| existing == id)
        {
            ids.push(id.to_owned());
        }
    }
    ids
}
