//! Normalization of Gitea repositories, issues, comments and timelines into core models.

use std::collections::BTreeMap;

use checklist_integration_core::{
    ExternalActor, ExternalComment, ExternalItem, ExternalItemCounts, ExternalItemSummary,
    ExternalScope, ExternalTimelineRef, ExternalVisibility, IntegrationProviderManifest,
    NormalizedExternalState, SourceError, parse_idempotency_marker,
};
use serde_json::Value;
use time::OffsetDateTime;

use crate::attachments::collect_gitea_attachments;
use crate::manifest::GITEA_PROVIDER_ID;
use crate::wire::{
    GiteaAsset, GiteaComment, GiteaIssue, GiteaRepo, GiteaTimelineEvent, GiteaUser,
    parse_optional_timestamp, parse_timestamp,
};

pub(crate) struct NormalizedItemBundle {
    pub(crate) host: String,
    pub(crate) scope: ExternalScope,
    pub(crate) observed_at: OffsetDateTime,
    pub(crate) issue: GiteaIssue,
    pub(crate) comments: Vec<GiteaComment>,
    pub(crate) timeline: Vec<GiteaTimelineEvent>,
    pub(crate) assets: Vec<GiteaAsset>,
    pub(crate) raw_payloads: BTreeMap<String, Value>,
}

pub(crate) fn split_owner_repo(scope: &ExternalScope) -> Result<(&str, &str), SourceError> {
    let raw = scope.canonical_id.trim();
    let Some((owner, repo)) = raw.split_once('/') else {
        return Err(SourceError::InvalidInput {
            field: "scope.canonical_id",
            message: format!("Gitea scope must be owner/repo, got '{raw}'"),
        });
    };
    if owner.is_empty() || repo.is_empty() || repo.contains('/') {
        return Err(SourceError::InvalidInput {
            field: "scope.canonical_id",
            message: format!("invalid Gitea repository scope '{raw}'"),
        });
    }
    Ok((owner, repo))
}

pub(crate) fn parse_issue_index(external_id: &str) -> Result<u64, SourceError> {
    let cleaned = external_id.trim().trim_start_matches('#');
    let index = cleaned
        .parse::<u64>()
        .map_err(|_| SourceError::InvalidInput {
            field: "external_id",
            message: format!("invalid Gitea issue index '{external_id}'"),
        })?;
    if index == 0 {
        return Err(SourceError::InvalidInput {
            field: "external_id",
            message: "Gitea issue index must be >= 1".to_owned(),
        });
    }
    Ok(index)
}

pub(crate) fn map_repo_to_scope(repo: GiteaRepo, host: &str) -> ExternalScope {
    let visibility = match (repo.private, repo.internal) {
        (false, false) => ExternalVisibility::Public,
        _ => ExternalVisibility::Private,
    };
    let mut metadata = BTreeMap::from([("repo_id".to_owned(), Value::from(repo.id))]);
    metadata.extend(
        repo.html_url
            .map(|url| ("html_url".to_owned(), Value::String(url))),
    );
    let canonical_id = repo.full_name.to_ascii_lowercase();
    ExternalScope {
        canonical_id,
        display_name: repo.full_name,
        visibility,
        host: host.to_owned(),
        metadata,
    }
}

pub(crate) fn is_gitea_pull_request(issue: &GiteaIssue) -> bool {
    issue.pull_request.is_some()
}

pub(crate) fn issue_matches_scope(scope: &ExternalScope, issue: &GiteaIssue) -> bool {
    let expected = scope.canonical_id.to_ascii_lowercase();
    if let Some(repo_name) = issue
        .repository
        .as_ref()
        .and_then(|r| r.full_name.as_deref())
        && !repo_name.eq_ignore_ascii_case(&expected)
    {
        return false;
    }
    let path_segment = format!("/{expected}/issues/");
    issue.html_url.to_ascii_lowercase().contains(&path_segment)
}

pub(crate) fn map_gitea_state(
    raw_state: &str,
    manifest: &IntegrationProviderManifest,
) -> (NormalizedExternalState, String) {
    let normalized = if raw_state.eq_ignore_ascii_case("open") {
        NormalizedExternalState::Open
    } else if raw_state.eq_ignore_ascii_case("closed") {
        NormalizedExternalState::Closed
    } else {
        NormalizedExternalState::Unknown
    };
    (normalized, manifest.state_label(normalized).to_owned())
}

pub(crate) fn map_issue_summary(
    scope: &ExternalScope,
    issue: &GiteaIssue,
    manifest: &IntegrationProviderManifest,
) -> Result<ExternalItemSummary, SourceError> {
    let (normalized_state, state_label) = map_gitea_state(&issue.state, manifest);
    let idx = issue.number;
    Ok(ExternalItemSummary {
        external_id: idx.to_string(),
        external_key: format!("{}#{idx}", scope.display_name),
        short_ref: format!("#{idx}"),
        url: issue.html_url.clone(),
        title: issue.title.clone(),
        normalized_state,
        state_label,
        created_at: parse_timestamp(&issue.created_at, "issue.created_at")?,
        updated_at: parse_timestamp(&issue.updated_at, "issue.updated_at")?,
        regression_of_resolved: false,
    })
}

pub(crate) fn assemble_external_item(
    bundle: NormalizedItemBundle,
    manifest: &IntegrationProviderManifest,
) -> Result<ExternalItem, SourceError> {
    let issue = bundle.issue;
    let (normalized_state, state_label) = map_gitea_state(&issue.state, manifest);
    let created_at = parse_timestamp(&issue.created_at, "issue.created_at")?;
    let updated_at = parse_timestamp(&issue.updated_at, "issue.updated_at")?;
    let (comments, mut all_assets) = normalize_comments(bundle.comments)?;
    all_assets.splice(0..0, bundle.assets);
    if let Some(inline) = issue.assets {
        all_assets.extend(inline);
    }
    let body_markdown = issue.body.unwrap_or_default();
    let attachments = collect_gitea_attachments(
        &all_assets,
        &body_markdown,
        &comments,
        manifest,
        &bundle.host,
    );
    let counts = build_counts(issue.comments, comments.len());
    Ok(ExternalItem {
        provider_id: GITEA_PROVIDER_ID.to_owned(),
        host: bundle.host,
        external_scope: bundle.scope.canonical_id,
        external_id: issue.number.to_string(),
        external_key: format!("{}#{}", bundle.scope.display_name, issue.number),
        short_ref: format!("#{}", issue.number),
        url: issue.html_url,
        title: issue.title,
        body_markdown,
        normalized_state,
        state_label,
        state_reason: None,
        visibility: bundle.scope.visibility,
        author: issue
            .user
            .map(GiteaUser::into_actor)
            .unwrap_or_else(ghost_actor),
        assignees: collect_assignees(issue.assignees, issue.assignee),
        labels: extract_label_names(issue.labels),
        milestone: issue.milestone.map(|m| m.title),
        issue_type: None,
        created_at,
        updated_at,
        observed_at: bundle.observed_at,
        counts,
        comments,
        timeline_refs: normalize_timeline(bundle.timeline),
        attachments,
        regression_of_resolved: false,
        kind_hint: None,
        priority_hint: None,
        raw_payloads: bundle.raw_payloads,
    })
}

fn build_counts(declared: Option<u64>, fetched_comments: usize) -> Option<ExternalItemCounts> {
    Some(ExternalItemCounts {
        events: None,
        users: None,
        last_seen_at: None,
        comments: declared.or(Some(fetched_comments as u64)),
        reactions: None,
    })
}

fn extract_label_names(labels: Option<Vec<crate::wire::GiteaLabel>>) -> Vec<String> {
    labels
        .unwrap_or_default()
        .into_iter()
        .map(|label| label.name)
        .collect()
}

fn collect_assignees(
    assignees: Option<Vec<GiteaUser>>,
    fallback_single: Option<GiteaUser>,
) -> Vec<ExternalActor> {
    let users = assignees.unwrap_or_default();
    if !users.is_empty() {
        return users.into_iter().map(GiteaUser::into_actor).collect();
    }
    fallback_single
        .into_iter()
        .map(GiteaUser::into_actor)
        .collect()
}

fn normalize_comments(
    raw_comments: Vec<GiteaComment>,
) -> Result<(Vec<ExternalComment>, Vec<GiteaAsset>), SourceError> {
    let mut normalized = Vec::with_capacity(raw_comments.len());
    let mut assets = Vec::new();
    for entry in raw_comments {
        if let Some(inline_assets) = entry.assets {
            assets.extend(inline_assets);
        }
        let body = entry.body.unwrap_or_default();
        let checklist_marker = parse_idempotency_marker(&body);
        let created_at = parse_timestamp(&entry.created_at, "comment.created_at")?;
        let updated_at = parse_optional_timestamp(entry.updated_at.as_deref());
        normalized.push(ExternalComment {
            external_comment_id: entry.id.to_string(),
            author: entry
                .user
                .map(GiteaUser::into_actor)
                .unwrap_or_else(ghost_actor),
            body_markdown: body,
            created_at,
            updated_at,
            checklist_marker,
        });
    }
    Ok((normalized, assets))
}

fn normalize_timeline(events: Vec<GiteaTimelineEvent>) -> Vec<ExternalTimelineRef> {
    events.into_iter().filter_map(map_timeline_entry).collect()
}

fn map_timeline_entry(event: GiteaTimelineEvent) -> Option<ExternalTimelineRef> {
    let raw_type = event.event_type?;
    let actor = event.user.map(|u| u.login);
    let at = parse_optional_timestamp(event.created_at.as_deref());
    if let Some(ref_issue) = event.ref_issue {
        let kind = if ref_issue.pull_request.is_some() {
            "linked_pull_request".to_owned()
        } else {
            raw_type
        };
        let key = ref_issue.number.map(|num| {
            ref_issue
                .repository
                .and_then(|r| r.full_name)
                .map_or_else(|| format!("#{num}"), |repo| format!("{repo}#{num}"))
        });
        return Some(ExternalTimelineRef {
            kind,
            external_key: key,
            url: ref_issue.html_url.or(event.html_url),
            actor,
            at,
        });
    }
    if matches!(
        raw_type.as_str(),
        "commit_ref" | "comment_ref" | "issue_ref" | "pull_ref" | "close" | "reopen"
    ) {
        return Some(ExternalTimelineRef {
            kind: raw_type,
            external_key: event.ref_commit_sha,
            url: event.html_url,
            actor,
            at,
        });
    }
    None
}

fn ghost_actor() -> ExternalActor {
    ExternalActor {
        handle: "ghost".to_owned(),
        display_name: None,
        is_bot: false,
    }
}
