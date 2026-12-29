//! Write-back actions on Sentry issues: idempotent notes, resolve, and unresolve (§6.1).

use reqwest::Method;
use serde_json::{Value, json};

use checklist_integration_core::{
    ActionAppliedVia, ActionReceiptState, EdgeRequestContext, ExternalAction, ExternalActionKind,
    ExternalActionReceipt, ExternalScope, IntegrationReasonCode, MarkerStyle, ResolvedCredential,
    SourceError, append_idempotency_marker, has_idempotency_marker, validate_public_safe_comment,
};

use crate::adapter::resolve::{put_issue_status, resolve_issue_with_ladder};
use crate::adapter::{SentryIssueSource, is_safe_slug, parse_scope_slugs};
use crate::api::issue::SentryComment;
use crate::http::ApiCall;
use crate::http::errors::ErrorContext;
use crate::http::headers::{parse_next_cursor, percent_encode};

const MAX_COMMENT_PAGES: usize = 10;

pub(super) struct ActionTarget<'a> {
    pub(super) region_host: &'a str,
    pub(super) org: &'a str,
    pub(super) project: &'a str,
    pub(super) external_id: &'a str,
}

pub(super) async fn apply_action(
    source: &SentryIssueSource,
    ctx: &EdgeRequestContext,
    credential: &ResolvedCredential,
    scope: &ExternalScope,
    external_id: &str,
    action: &ExternalAction,
) -> Result<ExternalActionReceipt, SourceError> {
    validate_action_request(source, external_id, action)?;
    let (org, project) = parse_scope_slugs(&scope.canonical_id)?;
    let region_host = source
        .resolve_region_host(ctx, credential, Some(&scope.host), &org)
        .await?;
    let target = ActionTarget {
        region_host: &region_host,
        org: &org,
        project: &project,
        external_id,
    };
    let existing =
        match lookup_marker_or_gone(source, ctx, credential, &target, &action.idempotency_marker)
            .await?
        {
            Ok(found) => found,
            Err(gone_receipt) => return Ok(gone_receipt),
        };
    let status_note = apply_status_transition(source, ctx, credential, &target, action).await?;
    if let Some(comment_id) = existing {
        let text = status_note.unwrap_or_else(|| "Note already posted on Sentry issue.".to_owned());
        return Ok(applied_receipt(
            ctx,
            ActionAppliedVia::AlreadyAppliedMarker,
            text,
            comment_id,
        ));
    }
    let posted_id = post_marked_comment(source, ctx, credential, &target, action).await?;
    let text = match status_note {
        Some(prefix) => format!("{prefix} Added note."),
        None => "Added note to Sentry issue.".to_owned(),
    };
    Ok(applied_receipt(
        ctx,
        ActionAppliedVia::Executed,
        text,
        posted_id,
    ))
}

async fn lookup_marker_or_gone(
    source: &SentryIssueSource,
    ctx: &EdgeRequestContext,
    credential: &ResolvedCredential,
    target: &ActionTarget<'_>,
    marker: &str,
) -> Result<Result<Option<String>, ExternalActionReceipt>, SourceError> {
    match find_existing_marker_comment(source, ctx, credential, target, marker).await {
        Ok(found) => Ok(Ok(found)),
        Err(SourceError::ItemDeletedOrTransferred { message, .. }) => {
            Ok(Err(item_gone_receipt(ctx, message)))
        }
        Err(err) => {
            let res: Result<Result<Option<String>, ExternalActionReceipt>, SourceError> = Err(err);
            source.evict_region_on_error(credential, target.org, &res);
            res
        }
    }
}

fn applied_receipt(
    ctx: &EdgeRequestContext,
    applied_via: ActionAppliedVia,
    text: String,
    external_action_id: String,
) -> ExternalActionReceipt {
    ExternalActionReceipt {
        state: ActionReceiptState::Applied,
        applied_via: Some(applied_via),
        text,
        at: ctx.observed_at,
        external_action_id: Some(external_action_id),
        reason_code: None,
    }
}

fn validate_action_request(
    source: &SentryIssueSource,
    external_id: &str,
    action: &ExternalAction,
) -> Result<(), SourceError> {
    if !source.manifest.capabilities.supports_action(action.kind) {
        return Err(SourceError::ActionUnsupported(action_kind_name(
            action.kind,
        )));
    }
    if !is_safe_slug(external_id) {
        return Err(SourceError::InvalidInput {
            field: "external_id",
            message: format!("invalid Sentry issue id '{external_id}'"),
        });
    }
    if action.idempotency_marker.trim().is_empty() {
        return Err(SourceError::InvalidInput {
            field: "idempotency_marker",
            message: "idempotency_marker must not be empty".to_owned(),
        });
    }
    validate_public_safe_comment(&action.comment_body).map_err(|violation| {
        SourceError::InvalidInput {
            field: "comment_body",
            message: format!("comment failed public-safety validation: {violation:?}"),
        }
    })
}

async fn find_existing_marker_comment(
    source: &SentryIssueSource,
    ctx: &EdgeRequestContext,
    credential: &ResolvedCredential,
    target: &ActionTarget<'_>,
    marker: &str,
) -> Result<Option<String>, SourceError> {
    let base = format!(
        "/api/0/organizations/{}/issues/{}/comments/",
        target.org, target.external_id
    );
    let mut cursor: Option<String> = None;
    for _ in 0..MAX_COMMENT_PAGES {
        let path = match cursor.as_deref() {
            Some(c) => format!("{base}?cursor={}", percent_encode(c)),
            None => base.clone(),
        };
        let resp = source
            .http
            .get_json::<Vec<SentryComment>>(
                ctx,
                credential,
                target.region_host,
                &path,
                ErrorContext::Item {
                    external_id: target.external_id,
                },
            )
            .await?;
        if let Some(comment) = resp
            .value
            .into_iter()
            .find(|comment| has_idempotency_marker(comment.body_text(), marker))
        {
            return Ok(Some(comment.id));
        }
        let next = parse_next_cursor(&resp.headers);
        if next.is_none() || next == cursor {
            break;
        }
        cursor = next;
    }
    Ok(None)
}

async fn apply_status_transition(
    source: &SentryIssueSource,
    ctx: &EdgeRequestContext,
    credential: &ResolvedCredential,
    target: &ActionTarget<'_>,
    action: &ExternalAction,
) -> Result<Option<String>, SourceError> {
    match action.kind {
        ExternalActionKind::Comment => Ok(None),
        ExternalActionKind::Resolve => {
            let mode = resolve_issue_with_ladder(source, ctx, credential, target, action).await?;
            Ok(Some(mode.summary_text()))
        }
        ExternalActionKind::Unresolve => {
            put_issue_status(
                source,
                ctx,
                credential,
                target,
                &json!({ "status": "unresolved" }),
            )
            .await?;
            Ok(Some("Unresolved Sentry issue.".to_owned()))
        }
        other => Err(SourceError::ActionUnsupported(action_kind_name(other))),
    }
}

async fn post_marked_comment(
    source: &SentryIssueSource,
    ctx: &EdgeRequestContext,
    credential: &ResolvedCredential,
    target: &ActionTarget<'_>,
    action: &ExternalAction,
) -> Result<String, SourceError> {
    let text = append_idempotency_marker(
        &action.comment_body,
        &action.idempotency_marker,
        MarkerStyle::Bracketed,
    );
    let path = format!(
        "/api/0/organizations/{}/issues/{}/comments/",
        target.org, target.external_id
    );
    let body: Value = json!({ "text": text });
    let call = ApiCall {
        method: Method::POST,
        logical_host: target.region_host,
        path_and_query: &path,
        body: Some(&body),
        err_ctx: ErrorContext::Item {
            external_id: target.external_id,
        },
    };
    let resp = source
        .http
        .call_json::<SentryComment>(ctx, credential, call)
        .await?;
    Ok(resp.value.id)
}

fn item_gone_receipt(ctx: &EdgeRequestContext, message: String) -> ExternalActionReceipt {
    ExternalActionReceipt {
        state: ActionReceiptState::Skipped,
        applied_via: Some(ActionAppliedVia::ItemGone),
        text: message,
        at: ctx.observed_at,
        external_action_id: None,
        reason_code: Some(IntegrationReasonCode::ItemDeletedOrTransferred),
    }
}

const fn action_kind_name(kind: ExternalActionKind) -> &'static str {
    match kind {
        ExternalActionKind::Comment => "comment",
        ExternalActionKind::CloseCompleted => "close_completed",
        ExternalActionKind::CloseNotPlanned => "close_not_planned",
        ExternalActionKind::Reopen => "reopen",
        ExternalActionKind::Resolve => "resolve",
        ExternalActionKind::Unresolve => "unresolve",
    }
}
