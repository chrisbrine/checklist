//! Marker-idempotent GitHub issue actions: comment, close (completed / not_planned) and reopen.

use checklist_integration_core::{
    ActionAppliedVia, ActionReceiptState, EdgeRequestContext, ExternalAction, ExternalActionKind,
    ExternalActionReceipt, ExternalScope, IntegrationReasonCode, MarkerStyle, SourceError,
    append_idempotency_marker, has_idempotency_marker, validate_public_safe_comment,
};
use reqwest::Method;
use serde_json::json;

use crate::http::{ApiRequest, GitHubHttpClient, NotFoundKind, parse_link_next_page};
use crate::mapping::{issue_belongs_to_scope, parse_issue_number, parse_scope_owner_repo};
use crate::wire::{GhComment, GhIssue};

const MAX_COMMENT_PAGES: usize = 20;

struct IssueTarget<'a> {
    owner: &'a str,
    repo: &'a str,
    number: u64,
}

impl IssueTarget<'_> {
    fn issue_path(&self) -> String {
        format!("/repos/{}/{}/issues/{}", self.owner, self.repo, self.number)
    }

    fn comments_path(&self) -> String {
        format!("{}/comments", self.issue_path())
    }
}

pub(crate) async fn apply_github_action(
    http: &GitHubHttpClient,
    bearer_token: &str,
    ctx: &EdgeRequestContext,
    scope: &ExternalScope,
    external_id: &str,
    action: &ExternalAction,
) -> Result<ExternalActionReceipt, SourceError> {
    if !http.manifest.capabilities.supports_action(action.kind) {
        return Err(SourceError::ActionUnsupported("action_kind"));
    }
    let (owner, repo) = parse_scope_owner_repo(scope)?;
    let target = IssueTarget {
        owner,
        repo,
        number: parse_issue_number(external_id)?,
    };
    let Some(issue) = fetch_issue_for_action(http, bearer_token, ctx, scope, &target).await? else {
        return Ok(item_gone_receipt(ctx));
    };
    execute_verified_action(http, bearer_token, ctx, &target, &issue, action).await
}

async fn execute_verified_action(
    http: &GitHubHttpClient,
    bearer_token: &str,
    ctx: &EdgeRequestContext,
    target: &IssueTarget<'_>,
    issue: &GhIssue,
    action: &ExternalAction,
) -> Result<ExternalActionReceipt, SourceError> {
    let comments = fetch_comments_for_marker(http, bearer_token, ctx, target).await?;
    if let Some(comment_id) = find_marker_comment_id(&comments, &action.idempotency_marker) {
        ensure_state_transition(http, bearer_token, ctx, target, issue, action.kind).await?;
        return Ok(applied_receipt(
            action.kind,
            ActionAppliedVia::AlreadyAppliedMarker,
            ctx,
            Some(comment_id),
        ));
    }
    let posted_id = maybe_post_comment(http, bearer_token, ctx, target, action).await?;
    let changed =
        ensure_state_transition(http, bearer_token, ctx, target, issue, action.kind).await?;
    let via = if posted_id.is_some() || changed {
        ActionAppliedVia::Executed
    } else {
        ActionAppliedVia::AlreadyInState
    };
    Ok(applied_receipt(action.kind, via, ctx, posted_id))
}

fn applied_receipt(
    kind: ExternalActionKind,
    via: ActionAppliedVia,
    ctx: &EdgeRequestContext,
    external_action_id: Option<String>,
) -> ExternalActionReceipt {
    ExternalActionReceipt {
        state: ActionReceiptState::Applied,
        applied_via: Some(via),
        text: receipt_summary(kind, via == ActionAppliedVia::AlreadyAppliedMarker),
        at: ctx.observed_at,
        external_action_id,
        reason_code: None,
    }
}

async fn fetch_issue_for_action(
    http: &GitHubHttpClient,
    bearer_token: &str,
    ctx: &EdgeRequestContext,
    scope: &ExternalScope,
    target: &IssueTarget<'_>,
) -> Result<Option<GhIssue>, SourceError> {
    let res = http
        .send_api(
            ctx,
            ApiRequest {
                method: Method::GET,
                path_and_query: target.issue_path(),
                bearer_token: Some(bearer_token),
                if_none_match: None,
                json_body: None,
                not_found: NotFoundKind::Item(target.number.to_string()),
            },
        )
        .await;
    match res {
        Ok(resp) => {
            let issue: GhIssue = GitHubHttpClient::parse_json(&resp.body)?;
            if issue.pull_request.is_some() || !issue_belongs_to_scope(scope, &issue) {
                return Ok(None);
            }
            Ok(Some(issue))
        }
        Err(SourceError::ItemDeletedOrTransferred { .. }) => Ok(None),
        Err(err) => Err(err),
    }
}

async fn fetch_comments_for_marker(
    http: &GitHubHttpClient,
    bearer_token: &str,
    ctx: &EdgeRequestContext,
    target: &IssueTarget<'_>,
) -> Result<Vec<GhComment>, SourceError> {
    let mut page = 1u32;
    let mut all = Vec::new();
    for _ in 0..MAX_COMMENT_PAGES {
        let resp = http
            .send_api(
                ctx,
                ApiRequest {
                    method: Method::GET,
                    path_and_query: format!("{}?per_page=100&page={page}", target.comments_path()),
                    bearer_token: Some(bearer_token),
                    if_none_match: None,
                    json_body: None,
                    not_found: NotFoundKind::Item(target.number.to_string()),
                },
            )
            .await?;
        let batch: Vec<GhComment> = GitHubHttpClient::parse_json(&resp.body)?;
        all.extend(batch);
        let Some(next) = parse_link_next_page(&resp.headers) else {
            break;
        };
        page = next;
    }
    Ok(all)
}

fn find_marker_comment_id(comments: &[GhComment], marker: &str) -> Option<String> {
    comments.iter().find_map(|comment| {
        let body = comment.body.as_deref()?;
        has_idempotency_marker(body, marker).then(|| comment.id.to_string())
    })
}

async fn maybe_post_comment(
    http: &GitHubHttpClient,
    bearer_token: &str,
    ctx: &EdgeRequestContext,
    target: &IssueTarget<'_>,
    action: &ExternalAction,
) -> Result<Option<String>, SourceError> {
    let trimmed = action.comment_body.trim();
    if trimmed.is_empty() && action.kind != ExternalActionKind::Comment {
        return Ok(None);
    }
    let payload = encode_marked_comment_payload(trimmed, &action.idempotency_marker)?;
    let resp = http
        .send_api(
            ctx,
            ApiRequest {
                method: Method::POST,
                path_and_query: target.comments_path(),
                bearer_token: Some(bearer_token),
                if_none_match: None,
                json_body: Some(payload),
                not_found: NotFoundKind::Item(target.number.to_string()),
            },
        )
        .await?;
    let created: GhComment = GitHubHttpClient::parse_json(&resp.body)?;
    Ok(Some(created.id.to_string()))
}

fn encode_marked_comment_payload(trimmed: &str, marker: &str) -> Result<Vec<u8>, SourceError> {
    validate_public_safe_comment(trimmed).map_err(|reason| SourceError::InvalidInput {
        field: "action.comment_body",
        message: format!("outbound GitHub comment rejected ({reason:?})"),
    })?;
    let content = append_idempotency_marker(trimmed, marker, MarkerStyle::HtmlComment);
    serde_json::to_vec(&json!({ "body": content })).map_err(|err| SourceError::InvalidInput {
        field: "action.comment_body",
        message: format!("cannot serialize GitHub comment JSON: {err}"),
    })
}

async fn ensure_state_transition(
    http: &GitHubHttpClient,
    bearer_token: &str,
    ctx: &EdgeRequestContext,
    target: &IssueTarget<'_>,
    issue: &GhIssue,
    kind: ExternalActionKind,
) -> Result<bool, SourceError> {
    let Some((target_state, target_reason)) = desired_state_patch(issue, kind) else {
        return Ok(false);
    };
    let payload = serde_json::to_vec(&json!({
        "state": target_state,
        "state_reason": target_reason,
    }))
    .map_err(|err| SourceError::InvalidInput {
        field: "action.kind",
        message: format!("failed encoding GitHub issue PATCH payload: {err}"),
    })?;
    http.send_api(
        ctx,
        ApiRequest {
            method: Method::PATCH,
            path_and_query: target.issue_path(),
            bearer_token: Some(bearer_token),
            if_none_match: None,
            json_body: Some(payload),
            not_found: NotFoundKind::Item(target.number.to_string()),
        },
    )
    .await?;
    Ok(true)
}

fn desired_state_patch(
    issue: &GhIssue,
    kind: ExternalActionKind,
) -> Option<(&'static str, &'static str)> {
    match kind {
        ExternalActionKind::Comment => None,
        ExternalActionKind::CloseCompleted => {
            let already = issue.state.eq_ignore_ascii_case("closed")
                && issue
                    .state_reason
                    .as_deref()
                    .is_some_and(|r| r.eq_ignore_ascii_case("completed"));
            (!already).then_some(("closed", "completed"))
        }
        ExternalActionKind::CloseNotPlanned => {
            let already = issue.state.eq_ignore_ascii_case("closed")
                && issue
                    .state_reason
                    .as_deref()
                    .is_some_and(|r| r.eq_ignore_ascii_case("not_planned"));
            (!already).then_some(("closed", "not_planned"))
        }
        ExternalActionKind::Reopen => {
            (!issue.state.eq_ignore_ascii_case("open")).then_some(("open", "reopened"))
        }
        ExternalActionKind::Resolve | ExternalActionKind::Unresolve => None,
    }
}

fn item_gone_receipt(ctx: &EdgeRequestContext) -> ExternalActionReceipt {
    ExternalActionReceipt {
        state: ActionReceiptState::Skipped,
        applied_via: Some(ActionAppliedVia::ItemGone),
        text: "Skipped: GitHub issue was deleted or transferred.".to_owned(),
        at: ctx.observed_at,
        external_action_id: None,
        reason_code: Some(IntegrationReasonCode::ItemDeletedOrTransferred),
    }
}

fn receipt_summary(kind: ExternalActionKind, replay: bool) -> String {
    let base = match kind {
        ExternalActionKind::Comment => "Posted comment on GitHub issue.",
        ExternalActionKind::CloseCompleted => "Closed GitHub issue as completed.",
        ExternalActionKind::CloseNotPlanned => "Closed GitHub issue as not planned.",
        ExternalActionKind::Reopen => "Reopened GitHub issue.",
        ExternalActionKind::Resolve | ExternalActionKind::Unresolve => "Updated GitHub issue.",
    };
    if replay {
        format!("{base} (already applied)")
    } else {
        base.to_owned()
    }
}
