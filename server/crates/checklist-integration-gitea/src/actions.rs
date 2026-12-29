//! Marker-idempotent Gitea write-back actions: comment, close and reopen (§6.1).

use checklist_integration_core::{
    ActionAppliedVia, ActionReceiptState, EdgeRequestContext, ExternalAction, ExternalActionKind,
    ExternalActionReceipt, ExternalScope, IntegrationReasonCode, MarkerStyle, ResolvedCredential,
    SourceError, append_idempotency_marker, has_idempotency_marker, validate_public_safe_comment,
};
use reqwest::Method;

use crate::http::{GiteaRequest, GiteaTransport, MissingPolicy, compute_next_page};
use crate::normalize::{
    is_gitea_pull_request, issue_matches_scope, parse_issue_index, split_owner_repo,
};
use crate::wire::{GiteaComment, GiteaCreateCommentPayload, GiteaIssue, GiteaPatchStatePayload};

const COMMENT_SCAN_MAX_PAGES: usize = 20;
const COMMENT_SCAN_LIMIT: u32 = 50;

struct GiteaIssueRoute<'a> {
    owner: &'a str,
    repo: &'a str,
    index: u64,
}

impl GiteaIssueRoute<'_> {
    fn issue_endpoint(&self) -> String {
        format!("/repos/{}/{}/issues/{}", self.owner, self.repo, self.index)
    }

    fn comments_endpoint(&self) -> String {
        format!("{}/comments", self.issue_endpoint())
    }
}

pub(crate) async fn execute_gitea_action(
    transport: &GiteaTransport,
    ctx: &EdgeRequestContext,
    credential: &ResolvedCredential,
    scope: &ExternalScope,
    external_id: &str,
    action: &ExternalAction,
) -> Result<ExternalActionReceipt, SourceError> {
    if !transport.manifest.capabilities.supports_action(action.kind) {
        return Err(SourceError::ActionUnsupported(unsupported_action_label(
            action.kind,
        )));
    }
    let (owner, repo) = split_owner_repo(scope)?;
    let route = GiteaIssueRoute {
        owner,
        repo,
        index: parse_issue_index(external_id)?,
    };
    let Some(issue) = load_target_issue(transport, ctx, credential, scope, &route).await? else {
        return Ok(skipped_gone_receipt(ctx));
    };
    apply_to_loaded_issue(transport, ctx, credential, &route, &issue, action).await
}

async fn apply_to_loaded_issue(
    transport: &GiteaTransport,
    ctx: &EdgeRequestContext,
    credential: &ResolvedCredential,
    route: &GiteaIssueRoute<'_>,
    issue: &GiteaIssue,
    action: &ExternalAction,
) -> Result<ExternalActionReceipt, SourceError> {
    let existing_id = if issue.comments == Some(0) {
        None
    } else {
        find_existing_marker_comment(
            transport,
            ctx,
            credential,
            route,
            &action.idempotency_marker,
        )
        .await?
    };
    if let Some(matched_id) = existing_id {
        let _ = sync_issue_state(transport, ctx, credential, route, issue, action.kind).await?;
        return Ok(build_applied_receipt(
            ctx,
            action.kind,
            ActionAppliedVia::AlreadyAppliedMarker,
            Some(matched_id),
            true,
        ));
    }
    let posted = post_marked_comment(transport, ctx, credential, route, action).await?;
    let transitioned =
        sync_issue_state(transport, ctx, credential, route, issue, action.kind).await?;
    let via = if posted.is_some() || transitioned {
        ActionAppliedVia::Executed
    } else {
        ActionAppliedVia::AlreadyInState
    };
    Ok(build_applied_receipt(ctx, action.kind, via, posted, false))
}

fn build_applied_receipt(
    ctx: &EdgeRequestContext,
    kind: ExternalActionKind,
    via: ActionAppliedVia,
    external_action_id: Option<String>,
    replay: bool,
) -> ExternalActionReceipt {
    ExternalActionReceipt {
        state: ActionReceiptState::Applied,
        applied_via: Some(via),
        text: format_receipt_text(kind, replay),
        at: ctx.observed_at,
        external_action_id,
        reason_code: None,
    }
}

const fn unsupported_action_label(kind: ExternalActionKind) -> &'static str {
    match kind {
        ExternalActionKind::CloseNotPlanned => "close_not_planned",
        ExternalActionKind::Resolve => "resolve",
        ExternalActionKind::Unresolve => "unresolve",
        _ => "action_kind",
    }
}

async fn load_target_issue(
    transport: &GiteaTransport,
    ctx: &EdgeRequestContext,
    credential: &ResolvedCredential,
    scope: &ExternalScope,
    route: &GiteaIssueRoute<'_>,
) -> Result<Option<GiteaIssue>, SourceError> {
    let res = transport
        .send(
            ctx,
            credential,
            GiteaRequest::get(
                route.issue_endpoint(),
                MissingPolicy::Item(route.index.to_string()),
            ),
        )
        .await;
    match res {
        Ok(resp) => {
            let issue: GiteaIssue = GiteaTransport::decode_json(&resp.body)?;
            if is_gitea_pull_request(&issue) || !issue_matches_scope(scope, &issue) {
                return Ok(None);
            }
            Ok(Some(issue))
        }
        Err(SourceError::ItemDeletedOrTransferred { .. }) => Ok(None),
        Err(other) => Err(other),
    }
}

async fn find_existing_marker_comment(
    transport: &GiteaTransport,
    ctx: &EdgeRequestContext,
    credential: &ResolvedCredential,
    route: &GiteaIssueRoute<'_>,
    marker: &str,
) -> Result<Option<String>, SourceError> {
    let mut page = 1u32;
    for _ in 0..COMMENT_SCAN_MAX_PAGES {
        let resp = transport
            .send(
                ctx,
                credential,
                GiteaRequest::get(
                    format!(
                        "{}?limit={COMMENT_SCAN_LIMIT}&page={page}",
                        route.comments_endpoint()
                    ),
                    MissingPolicy::Item(route.index.to_string()),
                ),
            )
            .await?;
        let batch: Vec<GiteaComment> = GiteaTransport::decode_json_list(&resp.body)?;
        let count = batch.len();
        if let Some(matched) = batch.iter().find_map(|entry| {
            let body = entry.body.as_deref()?;
            has_idempotency_marker(body, marker).then(|| entry.id.to_string())
        }) {
            return Ok(Some(matched));
        }
        let Some(next) = compute_next_page(&resp.headers, page, COMMENT_SCAN_LIMIT, count) else {
            break;
        };
        page = next;
    }
    Ok(None)
}

async fn post_marked_comment(
    transport: &GiteaTransport,
    ctx: &EdgeRequestContext,
    credential: &ResolvedCredential,
    route: &GiteaIssueRoute<'_>,
    action: &ExternalAction,
) -> Result<Option<String>, SourceError> {
    let Some(payload) = encode_marked_comment(action)? else {
        return Ok(None);
    };
    let resp = transport
        .send(
            ctx,
            credential,
            GiteaRequest::json(
                Method::POST,
                route.comments_endpoint(),
                payload,
                MissingPolicy::Item(route.index.to_string()),
            ),
        )
        .await?;
    let created: GiteaComment = GiteaTransport::decode_json(&resp.body)?;
    Ok(Some(created.id.to_string()))
}

fn encode_marked_comment(action: &ExternalAction) -> Result<Option<Vec<u8>>, SourceError> {
    let text = action.comment_body.trim();
    if text.is_empty() && !matches!(action.kind, ExternalActionKind::Comment) {
        return Ok(None);
    }
    validate_public_safe_comment(text).map_err(|reason| SourceError::InvalidInput {
        field: "action.comment_body",
        message: format!("Gitea comment rejected by public-safety validator: {reason:?}"),
    })?;
    let body =
        append_idempotency_marker(text, &action.idempotency_marker, MarkerStyle::HtmlComment);
    serde_json::to_vec(&GiteaCreateCommentPayload { body: &body })
        .map(Some)
        .map_err(|err| SourceError::InvalidInput {
            field: "action.comment_body",
            message: format!("failed serializing Gitea comment JSON: {err}"),
        })
}

async fn sync_issue_state(
    transport: &GiteaTransport,
    ctx: &EdgeRequestContext,
    credential: &ResolvedCredential,
    route: &GiteaIssueRoute<'_>,
    issue: &GiteaIssue,
    kind: ExternalActionKind,
) -> Result<bool, SourceError> {
    let target_state = match kind {
        ExternalActionKind::CloseCompleted if !issue.state.eq_ignore_ascii_case("closed") => {
            "closed"
        }
        ExternalActionKind::Reopen if !issue.state.eq_ignore_ascii_case("open") => "open",
        _ => return Ok(false),
    };
    let payload = serde_json::to_vec(&GiteaPatchStatePayload {
        state: target_state,
    })
    .map_err(|err| SourceError::InvalidInput {
        field: "action.kind",
        message: format!("failed encoding Gitea issue PATCH payload: {err}"),
    })?;
    transport
        .send(
            ctx,
            credential,
            GiteaRequest::json(
                Method::PATCH,
                route.issue_endpoint(),
                payload,
                MissingPolicy::Item(route.index.to_string()),
            ),
        )
        .await?;
    Ok(true)
}

fn skipped_gone_receipt(ctx: &EdgeRequestContext) -> ExternalActionReceipt {
    ExternalActionReceipt {
        state: ActionReceiptState::Skipped,
        applied_via: Some(ActionAppliedVia::ItemGone),
        text: "Skipped: Gitea issue was deleted or transferred.".to_owned(),
        at: ctx.observed_at,
        external_action_id: None,
        reason_code: Some(IntegrationReasonCode::ItemDeletedOrTransferred),
    }
}

fn format_receipt_text(kind: ExternalActionKind, replay: bool) -> String {
    let base = match kind {
        ExternalActionKind::Comment => "Posted comment on Gitea issue.",
        ExternalActionKind::CloseCompleted => "Closed Gitea issue.",
        ExternalActionKind::Reopen => "Reopened Gitea issue.",
        _ => "Updated Gitea issue.",
    };
    if replay {
        format!("{base} (already applied)")
    } else {
        base.to_owned()
    }
}
