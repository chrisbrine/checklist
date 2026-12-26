//! GitHub scope parsing, summary normalization and Draft ticket mapping.

mod item;

use std::collections::BTreeMap;

use checklist_integration_core as core;
use core::{
    ExternalItem, ExternalItemSummary, ExternalScope, ExternalVisibility,
    IntegrationProviderManifest, LinkMappingConfig, MappedDraftFields, NormalizedExternalState,
    SourceError, TicketKind, default_map_item_to_draft,
};
use serde_json::Value;

use crate::wire::{GhIssue, GhRepo, parse_rfc3339};

pub(crate) use item::{FullItemInputs, build_external_item};

pub(crate) fn parse_scope_owner_repo(scope: &ExternalScope) -> Result<(&str, &str), SourceError> {
    let canonical = scope.canonical_id.trim();
    let Some((owner, repo)) = canonical.split_once('/') else {
        return Err(SourceError::InvalidInput {
            field: "scope.canonical_id",
            message: format!("GitHub scope must be owner/repo, got '{canonical}'"),
        });
    };
    if owner.is_empty() || repo.is_empty() || repo.contains('/') {
        return Err(SourceError::InvalidInput {
            field: "scope.canonical_id",
            message: format!("invalid GitHub owner/repo '{canonical}'"),
        });
    }
    Ok((owner, repo))
}

pub(crate) fn parse_issue_number(external_id: &str) -> Result<u64, SourceError> {
    let trimmed = external_id.trim().trim_start_matches('#');
    let number = trimmed
        .parse::<u64>()
        .map_err(|_| SourceError::InvalidInput {
            field: "external_id",
            message: format!("invalid GitHub issue number '{external_id}'"),
        })?;
    if number == 0 {
        return Err(SourceError::InvalidInput {
            field: "external_id",
            message: "GitHub issue number must be positive".to_owned(),
        });
    }
    Ok(number)
}

pub(crate) fn repo_to_scope(repo: GhRepo) -> ExternalScope {
    let is_private = repo
        .visibility
        .as_deref()
        .map_or(repo.private, |v| !v.eq_ignore_ascii_case("public"));
    let visibility = if is_private {
        ExternalVisibility::Private
    } else {
        ExternalVisibility::Public
    };
    let mut metadata = BTreeMap::from([("repo_id".to_owned(), Value::from(repo.id))]);
    if let Some(html_url) = repo.html_url {
        metadata.insert("html_url".to_owned(), Value::String(html_url));
    }
    ExternalScope {
        canonical_id: repo.full_name.to_ascii_lowercase(),
        display_name: repo.full_name,
        visibility,
        host: "github.com".to_owned(),
        metadata,
    }
}

pub(crate) fn is_pull_request(issue: &GhIssue) -> bool {
    issue.pull_request.is_some()
}

pub(crate) fn issue_belongs_to_scope(scope: &ExternalScope, issue: &GhIssue) -> bool {
    let expected = scope.canonical_id.to_ascii_lowercase();
    if let Some(repo_url) = &issue.repository_url {
        let lower = repo_url.trim_end_matches('/').to_ascii_lowercase();
        if !lower.ends_with(&format!("/repos/{expected}")) {
            return false;
        }
    }
    let html_lower = issue.html_url.to_ascii_lowercase();
    let expected_prefix = format!("https://github.com/{expected}/issues/");
    html_lower.starts_with(&expected_prefix)
}

pub(crate) fn normalize_issue_state(
    state: &str,
    state_reason: Option<&str>,
    manifest: &IntegrationProviderManifest,
) -> (NormalizedExternalState, String) {
    let normalized = if state.eq_ignore_ascii_case("open") {
        NormalizedExternalState::Open
    } else if state.eq_ignore_ascii_case("closed") {
        match state_reason {
            Some(reason) if reason.eq_ignore_ascii_case("not_planned") => {
                NormalizedExternalState::Ignored
            }
            _ => NormalizedExternalState::Closed,
        }
    } else {
        NormalizedExternalState::Unknown
    };
    let label = manifest.state_label(normalized).to_owned();
    (normalized, label)
}

pub(crate) fn issue_to_summary(
    scope: &ExternalScope,
    issue: &GhIssue,
    manifest: &IntegrationProviderManifest,
) -> Result<ExternalItemSummary, SourceError> {
    let (normalized_state, state_label) =
        normalize_issue_state(&issue.state, issue.state_reason.as_deref(), manifest);
    let number = issue.number;
    let short_ref = format!("#{number}");
    let external_key = format!("{}{short_ref}", scope.display_name);
    Ok(ExternalItemSummary {
        external_id: number.to_string(),
        external_key,
        short_ref,
        url: issue.html_url.clone(),
        title: issue.title.clone(),
        normalized_state,
        state_label,
        created_at: parse_rfc3339(&issue.created_at, "created_at")?,
        updated_at: parse_rfc3339(&issue.updated_at, "updated_at")?,
        regression_of_resolved: false,
    })
}

/// Map a normalized GitHub issue into Draft ticket fields, applying `issue_type` fallback
/// only when no explicit label or `LinkMappingConfig` override matched.
pub(crate) fn map_github_item_to_draft(
    item: &ExternalItem,
    link: &LinkMappingConfig,
) -> MappedDraftFields {
    let mut mapped = default_map_item_to_draft(item, link);
    let label_matched = has_explicit_kind_label(item, link);
    if item.kind_hint.is_none()
        && !label_matched
        && let Some(issue_type) = item.issue_type.as_deref()
    {
        match issue_type.trim().to_ascii_lowercase().as_str() {
            "bug" => mapped.kind = TicketKind::Bug,
            "question" => mapped.kind = TicketKind::Question,
            _ => {}
        }
    }
    mapped
}

fn has_explicit_kind_label(item: &ExternalItem, link: &LinkMappingConfig) -> bool {
    item.labels.iter().any(|label| {
        let lower = label.trim().to_ascii_lowercase();
        matches!(lower.as_str(), "bug" | "question")
            || link
                .label_kind_overrides
                .keys()
                .any(|key| key.eq_ignore_ascii_case(&lower))
    })
}
