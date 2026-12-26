//! Full `ExternalItem` assembly from GitHub issue, comments, timeline and sub-issues.

use std::collections::BTreeMap;

use checklist_integration_core::{
    ExternalActor, ExternalComment, ExternalItem, ExternalItemCounts, ExternalScope,
    ExternalTimelineRef, IntegrationProviderManifest, SourceError, parse_idempotency_marker,
};
use serde_json::Value;
use time::OffsetDateTime;

use crate::attachments::extract_attachments;
use crate::manifest::GITHUB_PROVIDER_ID;
use crate::mapping::normalize_issue_state;
use crate::wire::{
    GhComment, GhIssue, GhSubIssue, GhTimelineEvent, parse_optional_rfc3339, parse_rfc3339,
};

pub(crate) struct FullItemInputs {
    pub(crate) scope: ExternalScope,
    pub(crate) observed_at: OffsetDateTime,
    pub(crate) issue: GhIssue,
    pub(crate) comments: Vec<GhComment>,
    pub(crate) timeline: Vec<GhTimelineEvent>,
    pub(crate) sub_issues: Vec<GhSubIssue>,
    pub(crate) raw_payloads: BTreeMap<String, Value>,
}

pub(crate) fn build_external_item(
    inputs: FullItemInputs,
    manifest: &IntegrationProviderManifest,
) -> Result<ExternalItem, SourceError> {
    let issue = inputs.issue;
    let _issue_meta = (issue.id, issue.locked);
    let (normalized_state, state_label) =
        normalize_issue_state(&issue.state, issue.state_reason.as_deref(), manifest);
    let created_at = parse_rfc3339(&issue.created_at, "created_at")?;
    let updated_at = parse_rfc3339(&issue.updated_at, "updated_at")?;
    let comments = map_comments(inputs.comments)?;
    let mut timeline_refs = map_timeline_events(inputs.timeline);
    timeline_refs.extend(map_sub_issues(inputs.sub_issues));
    let counts = build_issue_counts(&issue, comments.len());
    let body_markdown = issue.body.unwrap_or_default();
    let attachments = extract_attachments(&body_markdown, &comments, manifest);
    let assignees = issue
        .assignees
        .into_iter()
        .map(crate::wire::GhUser::into_actor)
        .collect();
    Ok(ExternalItem {
        provider_id: GITHUB_PROVIDER_ID.to_owned(),
        host: "github.com".to_owned(),
        external_scope: inputs.scope.canonical_id,
        external_id: issue.number.to_string(),
        external_key: format!("{}#{}", inputs.scope.display_name, issue.number),
        short_ref: format!("#{}", issue.number),
        url: issue.html_url,
        title: issue.title,
        body_markdown,
        normalized_state,
        state_label,
        state_reason: issue.state_reason,
        visibility: inputs.scope.visibility,
        author: issue
            .user
            .map(crate::wire::GhUser::into_actor)
            .unwrap_or_else(unknown_actor),
        assignees,
        labels: issue.labels.into_iter().map(|l| l.name).collect(),
        milestone: issue.milestone.map(|m| m.title),
        issue_type: issue.issue_type.map(|t| t.name),
        created_at,
        updated_at,
        observed_at: inputs.observed_at,
        counts,
        comments,
        timeline_refs,
        attachments,
        regression_of_resolved: false,
        kind_hint: None,
        priority_hint: None,
        raw_payloads: inputs.raw_payloads,
    })
}

fn build_issue_counts(issue: &GhIssue, comment_count: usize) -> Option<ExternalItemCounts> {
    Some(ExternalItemCounts {
        events: None,
        users: None,
        last_seen_at: None,
        comments: issue.comments.or(Some(comment_count as u64)),
        reactions: issue.reactions.as_ref().map(|r| r.total_count),
    })
}

fn map_comments(raw_comments: Vec<GhComment>) -> Result<Vec<ExternalComment>, SourceError> {
    let mut out = Vec::with_capacity(raw_comments.len());
    for comment in raw_comments {
        let body = comment.body.unwrap_or_default();
        let checklist_marker = parse_idempotency_marker(&body);
        let created_at = parse_rfc3339(&comment.created_at, "comment.created_at")?;
        let updated_at = parse_optional_rfc3339(comment.updated_at.as_deref());
        out.push(ExternalComment {
            external_comment_id: comment.id.to_string(),
            author: comment
                .user
                .map(crate::wire::GhUser::into_actor)
                .unwrap_or_else(unknown_actor),
            body_markdown: body,
            created_at,
            updated_at,
            checklist_marker,
        });
    }
    Ok(out)
}

fn map_timeline_events(events: Vec<GhTimelineEvent>) -> Vec<ExternalTimelineRef> {
    events
        .into_iter()
        .filter_map(convert_timeline_event)
        .collect()
}

fn convert_timeline_event(event: GhTimelineEvent) -> Option<ExternalTimelineRef> {
    let raw_kind = event.event?;
    let actor = event.actor.map(|a| a.login);
    let at = parse_optional_rfc3339(event.created_at.as_deref());
    if let Some(src_issue) = event.source.and_then(|s| s.issue) {
        let kind = if src_issue.pull_request.is_some() {
            "linked_pull_request".to_owned()
        } else {
            raw_kind
        };
        let key = src_issue.number.map(|num| {
            src_issue.repository.map_or_else(
                || format!("#{num}"),
                |repo| format!("{}#{num}", repo.full_name),
            )
        });
        return Some(ExternalTimelineRef {
            kind,
            external_key: key,
            url: src_issue.html_url,
            actor,
            at,
        });
    }
    if matches!(
        raw_kind.as_str(),
        "referenced" | "connected" | "disconnected" | "closed" | "reopened" | "transferred"
    ) {
        return Some(ExternalTimelineRef {
            kind: raw_kind,
            external_key: event.commit_id,
            url: event.commit_url.or(event.html_url),
            actor,
            at,
        });
    }
    None
}

fn map_sub_issues(sub_issues: Vec<GhSubIssue>) -> Vec<ExternalTimelineRef> {
    sub_issues
        .into_iter()
        .map(|sub| {
            let repo = sub
                .repository_url
                .as_deref()
                .and_then(|url| url.rsplit_once("/repos/"))
                .map(|(_, slug)| slug.trim_end_matches('/'));
            let key = repo.map_or_else(
                || format!("#{}", sub.number),
                |slug| format!("{slug}#{}", sub.number),
            );
            ExternalTimelineRef {
                kind: "sub_issue".to_owned(),
                external_key: Some(key),
                url: Some(sub.html_url),
                actor: sub.user.map(|u| u.login),
                at: parse_optional_rfc3339(sub.created_at.as_deref()),
            }
        })
        .collect()
}

fn unknown_actor() -> ExternalActor {
    ExternalActor {
        handle: "ghost".to_owned(),
        display_name: None,
        is_bot: false,
    }
}
