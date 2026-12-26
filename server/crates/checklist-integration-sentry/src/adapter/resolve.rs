//! Sentry issue resolution fallback ladder (`inCommit` -> `inNextRelease` -> plain `resolved`).

use reqwest::Method;
use serde_json::{Value, json};

use checklist_integration_core::{
    EdgeRequestContext, ExternalAction, ResolvePreference, ResolvedCredential, SourceError,
};

use crate::adapter::SentryIssueSource;
use crate::adapter::actions::ActionTarget;
use crate::api::issue::SentryIssue;
use crate::api::{SentryReleaseSummary, SentryRepository};
use crate::http::ApiCall;
use crate::http::errors::ErrorContext;

#[derive(Clone, Debug)]
pub(super) enum ResolveMode {
    InCommit { repository: String, commit: String },
    InNextRelease,
    Plain,
}

impl ResolveMode {
    fn payload(&self) -> Value {
        match self {
            Self::InCommit { repository, commit } => json!({
                "status": "resolved",
                "statusDetails": {
                    "inCommit": {
                        "commit": commit,
                        "repository": repository,
                    }
                }
            }),
            Self::InNextRelease => json!({
                "status": "resolved",
                "statusDetails": { "inNextRelease": true }
            }),
            Self::Plain => json!({
                "status": "resolved",
                "statusDetails": {}
            }),
        }
    }

    pub(super) fn summary_text(&self) -> String {
        match self {
            Self::InCommit { commit, .. } => {
                let short = &commit[..commit.len().min(7)];
                format!("Resolved Sentry issue in commit {short}.")
            }
            Self::InNextRelease => "Resolved Sentry issue in next release.".to_owned(),
            Self::Plain => "Resolved Sentry issue.".to_owned(),
        }
    }
}

pub(super) async fn resolve_issue_with_ladder(
    source: &SentryIssueSource,
    ctx: &EdgeRequestContext,
    credential: &ResolvedCredential,
    target: &ActionTarget<'_>,
    action: &ExternalAction,
) -> Result<ResolveMode, SourceError> {
    if let Some(mode) = try_resolve_in_commit(source, ctx, credential, target, action).await? {
        return Ok(mode);
    }
    if let Some(mode) = try_resolve_in_next_release(source, ctx, credential, target, action).await?
    {
        return Ok(mode);
    }
    let plain = ResolveMode::Plain;
    put_issue_status(source, ctx, credential, target, &plain.payload()).await?;
    Ok(plain)
}

async fn try_resolve_in_commit(
    source: &SentryIssueSource,
    ctx: &EdgeRequestContext,
    credential: &ResolvedCredential,
    target: &ActionTarget<'_>,
    action: &ExternalAction,
) -> Result<Option<ResolveMode>, SourceError> {
    if !matches!(
        action.resolve_preference,
        None | Some(ResolvePreference::InCommit)
    ) {
        return Ok(None);
    }
    let Some(commit) = action
        .commit_sha
        .as_deref()
        .map(str::trim)
        .filter(|sha| !sha.is_empty())
    else {
        return Ok(None);
    };
    let Some(repository) = find_active_repository(source, ctx, credential, target).await? else {
        return Ok(None);
    };
    let mode = ResolveMode::InCommit {
        repository,
        commit: commit.to_owned(),
    };
    Ok(try_put_resolve(source, ctx, credential, target, &mode)
        .await?
        .then_some(mode))
}

async fn try_resolve_in_next_release(
    source: &SentryIssueSource,
    ctx: &EdgeRequestContext,
    credential: &ResolvedCredential,
    target: &ActionTarget<'_>,
    action: &ExternalAction,
) -> Result<Option<ResolveMode>, SourceError> {
    if action.resolve_preference == Some(ResolvePreference::Plain) {
        return Ok(None);
    }
    if !has_tracked_releases(source, ctx, credential, target).await? {
        return Ok(None);
    }
    let mode = ResolveMode::InNextRelease;
    Ok(try_put_resolve(source, ctx, credential, target, &mode)
        .await?
        .then_some(mode))
}

async fn try_put_resolve(
    source: &SentryIssueSource,
    ctx: &EdgeRequestContext,
    credential: &ResolvedCredential,
    target: &ActionTarget<'_>,
    mode: &ResolveMode,
) -> Result<bool, SourceError> {
    match put_issue_status(source, ctx, credential, target, &mode.payload()).await {
        Ok(()) => Ok(true),
        Err(SourceError::ProviderUnreachable {
            status: Some(400), ..
        }) => Ok(false),
        Err(err) => Err(err),
    }
}

pub(super) async fn put_issue_status(
    source: &SentryIssueSource,
    ctx: &EdgeRequestContext,
    credential: &ResolvedCredential,
    target: &ActionTarget<'_>,
    body: &Value,
) -> Result<(), SourceError> {
    let path = format!(
        "/api/0/organizations/{}/issues/{}/",
        target.org, target.external_id
    );
    let call = ApiCall {
        method: Method::PUT,
        logical_host: target.region_host,
        path_and_query: &path,
        body: Some(body),
        err_ctx: ErrorContext::Item {
            external_id: target.external_id,
        },
    };
    let _ = source
        .http
        .call_json::<Value>(ctx, credential, call)
        .await?;
    Ok(())
}

async fn find_active_repository(
    source: &SentryIssueSource,
    ctx: &EdgeRequestContext,
    credential: &ResolvedCredential,
    target: &ActionTarget<'_>,
) -> Result<Option<String>, SourceError> {
    let path = format!("/api/0/organizations/{}/repos/", target.org);
    match source
        .http
        .get_json::<Vec<SentryRepository>>(
            ctx,
            credential,
            target.region_host,
            &path,
            ErrorContext::General,
        )
        .await
    {
        Ok(resp) => Ok(resp
            .value
            .into_iter()
            .find(|repo| {
                repo.status
                    .as_deref()
                    .is_none_or(|s| s.eq_ignore_ascii_case("active"))
            })
            .map(|repo| repo.name)),
        Err(SourceError::PermissionMissing { .. })
        | Err(SourceError::ProviderUnreachable {
            status: Some(404), ..
        }) => Ok(None),
        Err(err) => Err(err),
    }
}

async fn has_tracked_releases(
    source: &SentryIssueSource,
    ctx: &EdgeRequestContext,
    credential: &ResolvedCredential,
    target: &ActionTarget<'_>,
) -> Result<bool, SourceError> {
    let issue_path = format!(
        "/api/0/organizations/{}/issues/{}/",
        target.org, target.external_id
    );
    if let Ok(resp) = source
        .http
        .get_json::<SentryIssue>(
            ctx,
            credential,
            target.region_host,
            &issue_path,
            ErrorContext::Item {
                external_id: target.external_id,
            },
        )
        .await
        && resp.value.release_version().is_some()
    {
        return Ok(true);
    }
    let releases_path = format!(
        "/api/0/projects/{}/{}/releases/?per_page=1",
        target.org, target.project
    );
    match source
        .http
        .get_json::<Vec<SentryReleaseSummary>>(
            ctx,
            credential,
            target.region_host,
            &releases_path,
            ErrorContext::Scope {
                scope: target.project,
            },
        )
        .await
    {
        Ok(resp) => Ok(resp.value.iter().any(|r| !r.version.trim().is_empty())),
        Err(SourceError::ScopeNotFound { .. })
        | Err(SourceError::PermissionMissing { .. })
        | Err(SourceError::ProviderUnreachable {
            status: Some(404), ..
        }) => Ok(false),
        Err(err) => Err(err),
    }
}
