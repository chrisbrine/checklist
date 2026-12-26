//! Assembly of normalized `ExternalItem`, comments, attachments and regression metadata.

use std::collections::BTreeMap;

use serde_json::Value;
use time::OffsetDateTime;

use checklist_integration_core::{
    ExternalActor, ExternalAttachmentRef, ExternalComment, ExternalItem, ExternalItemCounts,
    ExternalScope, ExternalTimelineRef, ExternalVisibility, NormalizedExternalState, TicketKind,
    parse_idempotency_marker,
};

use crate::adapter::fetch::IssueTarget;
use crate::adapter::{SentryIssueSource, map_sentry_state};
use crate::api::event::SentryEvent;
use crate::api::issue::{SentryActivity, SentryAttachment, SentryComment, SentryIssue};
use crate::api::parse_timestamp;
use crate::manifest::SENTRY_PROVIDER_ID;
use crate::mapping::compute_sentry_priority;
use crate::render::render_sentry_body;

pub(super) struct AssembleArgs<'a> {
    pub(super) source: &'a SentryIssueSource,
    pub(super) scope: &'a ExternalScope,
    pub(super) target: &'a IssueTarget<'a>,
    pub(super) observed_at: OffsetDateTime,
    pub(super) issue: SentryIssue,
    pub(super) recommended: Option<&'a SentryEvent>,
    pub(super) latest: Option<&'a SentryEvent>,
    pub(super) comments: Vec<ExternalComment>,
    pub(super) attachments: Vec<ExternalAttachmentRef>,
    pub(super) raw_payloads: BTreeMap<String, Value>,
}

pub(super) fn map_attachment_ref(
    target: &IssueTarget<'_>,
    event_id: &str,
    att: SentryAttachment,
) -> ExternalAttachmentRef {
    let download_url = att
        .download_url
        .filter(|u| !u.trim().is_empty())
        .unwrap_or_else(|| {
            format!(
                "https://{}/api/0/projects/{}/{}/events/{event_id}/attachments/{}/?download=1",
                target.region_host, target.org, target.project, att.id
            )
        });
    ExternalAttachmentRef {
        external_attachment_id: Some(att.id),
        filename: att.name,
        media_type: att.mimetype,
        declared_bytes: att.size,
        download_url,
        requires_provider_auth: true,
        skip_reason: None,
    }
}

pub(super) fn map_comment(comment: SentryComment, fallback: OffsetDateTime) -> ExternalComment {
    let body = comment.body_text().to_owned();
    let marker = parse_idempotency_marker(&body);
    let author = comment
        .user
        .map(|u| ExternalActor {
            handle: u
                .username
                .or(u.email)
                .or_else(|| u.name.clone())
                .unwrap_or_else(|| "sentry".to_owned()),
            display_name: u.name,
            is_bot: false,
        })
        .unwrap_or_else(sentry_bot_actor);
    ExternalComment {
        external_comment_id: comment.id,
        author,
        body_markdown: body,
        created_at: parse_timestamp(comment.date_created.as_deref(), fallback),
        updated_at: None,
        checklist_marker: marker,
    }
}

pub(super) fn assemble_item(args: AssembleArgs<'_>) -> ExternalItem {
    let (normalized_state, state_label) =
        map_sentry_state(&args.issue.status, &args.source.manifest);
    let created_at = parse_timestamp(args.issue.first_seen.as_deref(), args.observed_at);
    let updated_at = parse_timestamp(args.issue.last_seen.as_deref(), created_at);
    let short_ref = issue_short_ref(&args.issue);
    let url = resolve_issue_url(args.source, args.target, &args.issue);
    let counts = build_counts(&args.issue, updated_at, args.comments.len());
    let priority =
        compute_sentry_priority(args.issue.level.as_deref(), counts.events, counts.users);
    let regression = detect_regression(normalized_state, &args.issue, &args.comments);
    let body_markdown = render_sentry_body(&args.issue, args.recommended, args.latest);
    let labels = collect_issue_labels(&args.issue, args.recommended.or(args.latest));
    let assignees = map_assignee(&args.issue);
    let timeline_refs = map_activity_timeline(&args.issue.activity, args.observed_at);
    let milestone = args.issue.release_version().map(ToOwned::to_owned);
    let issue_type = args
        .issue
        .metadata
        .as_ref()
        .and_then(|m| m.error_type.clone());
    ExternalItem {
        provider_id: SENTRY_PROVIDER_ID.to_owned(),
        host: args.target.region_host.to_owned(),
        external_scope: args.scope.canonical_id.clone(),
        external_id: args.issue.id,
        external_key: short_ref.clone(),
        short_ref,
        url,
        title: args.issue.title,
        body_markdown,
        normalized_state,
        state_label,
        state_reason: args.issue.substatus,
        visibility: ExternalVisibility::Private,
        author: sentry_bot_actor(),
        assignees,
        labels,
        milestone,
        issue_type,
        created_at,
        updated_at,
        observed_at: args.observed_at,
        counts: Some(counts),
        comments: args.comments,
        timeline_refs,
        attachments: args.attachments,
        regression_of_resolved: regression,
        kind_hint: Some(TicketKind::Bug),
        priority_hint: Some(priority),
        raw_payloads: args.raw_payloads,
    }
}

fn issue_short_ref(issue: &SentryIssue) -> String {
    if issue.short_id.trim().is_empty() {
        issue.id.clone()
    } else {
        issue.short_id.clone()
    }
}

fn resolve_issue_url(
    source: &SentryIssueSource,
    target: &IssueTarget<'_>,
    issue: &SentryIssue,
) -> String {
    issue
        .permalink
        .clone()
        .filter(|u| source.manifest.url_allowed(u, None))
        .unwrap_or_else(|| {
            format!(
                "https://{}/organizations/{}/issues/{}/",
                target.region_host, target.org, issue.id
            )
        })
}

fn build_counts(
    issue: &SentryIssue,
    updated_at: OffsetDateTime,
    comment_count: usize,
) -> ExternalItemCounts {
    ExternalItemCounts {
        events: issue.event_count(),
        users: issue.user_count,
        last_seen_at: Some(updated_at),
        comments: Some(comment_count as u64),
        reactions: None,
    }
}

fn sentry_bot_actor() -> ExternalActor {
    ExternalActor {
        handle: "sentry".to_owned(),
        display_name: Some("Sentry".to_owned()),
        is_bot: true,
    }
}

fn detect_regression(
    state: NormalizedExternalState,
    issue: &SentryIssue,
    comments: &[ExternalComment],
) -> bool {
    if state != NormalizedExternalState::Open {
        return false;
    }
    if issue.is_native_regression() {
        return true;
    }
    let resolved_before = issue
        .activity
        .iter()
        .any(|act| act.kind.starts_with("set_resolved"));
    let has_checklist_note = comments.iter().any(|c| c.checklist_marker.is_some());
    resolved_before && has_checklist_note
}

fn collect_issue_labels(issue: &SentryIssue, event: Option<&SentryEvent>) -> Vec<String> {
    let mut labels = Vec::new();
    if let Some(level) = issue.level.as_deref().filter(|l| !l.trim().is_empty()) {
        labels.push(format!("level:{}", level.trim().to_ascii_lowercase()));
    }
    if let Some(env) = event.and_then(|e| e.tag("environment")) {
        labels.push(format!("environment:{env}"));
    }
    for entry in issue_tag_entries(issue) {
        if !labels.contains(&entry) {
            labels.push(entry);
        }
    }
    labels
}

fn issue_tag_entries(issue: &SentryIssue) -> impl Iterator<Item = String> + '_ {
    issue.tags.iter().filter_map(|tag| {
        let top = tag.top_values.first()?;
        (!tag.key.is_empty() && !top.value.is_empty()).then(|| format!("{}:{}", tag.key, top.value))
    })
}

fn map_assignee(issue: &SentryIssue) -> Vec<ExternalActor> {
    issue
        .assigned_to
        .as_ref()
        .map(|a| {
            let handle = a
                .email
                .clone()
                .or_else(|| a.name.clone())
                .or_else(|| a.id.clone())
                .unwrap_or_else(|| "assigned".to_owned());
            vec![ExternalActor {
                handle,
                display_name: a.name.clone(),
                is_bot: false,
            }]
        })
        .unwrap_or_default()
}

fn map_activity_timeline(
    activities: &[SentryActivity],
    fallback: OffsetDateTime,
) -> Vec<ExternalTimelineRef> {
    activities
        .iter()
        .map(|act| ExternalTimelineRef {
            kind: act.kind.clone(),
            external_key: None,
            url: None,
            actor: act
                .user
                .as_ref()
                .and_then(|u| u.username.clone().or_else(|| u.name.clone())),
            at: Some(parse_timestamp(act.date_created.as_deref(), fallback)),
        })
        .collect()
}
