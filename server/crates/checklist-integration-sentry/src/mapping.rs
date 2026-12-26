//! Sentry-specific Draft ticket mapping (`IssueSource::map_item_to_draft`, §4.2, CL-753).

use std::collections::BTreeSet;

use serde_json::Value;

use checklist_integration_core::{
    BugStarterFields, ExternalItem, LinkMappingConfig, MappedDraftFields, TicketKind,
    TicketPriority, normalize_ticket_title, truncate_utf8_bytes,
};

use crate::api::event::SentryEvent;
use crate::api::issue::SentryIssue;
use crate::render::{format_breadcrumb, format_frame};

const REPRODUCTION_MAX_BYTES: usize = 16_000;
const ACTUAL_MAX_BYTES: usize = 4_000;
const PLATFORM_MAX_BYTES: usize = 200;
const BUILD_MAX_BYTES: usize = 500;
const MAX_SUMMARY_BREADCRUMBS: usize = 12;
const MAX_IN_APP_FRAMES: usize = 10;

/// Compute Sentry ticket priority from error level and event/user frequency (§4.2).
pub(crate) fn compute_sentry_priority(
    level: Option<&str>,
    events: Option<u64>,
    users: Option<u64>,
) -> TicketPriority {
    let ev = events.unwrap_or(0);
    let usr = users.unwrap_or(0);
    match level
        .unwrap_or("error")
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "fatal" => {
            if ev >= 100 || usr >= 25 {
                TicketPriority::Urgent
            } else {
                TicketPriority::High
            }
        }
        "error" => {
            if ev >= 1_000 || usr >= 100 {
                TicketPriority::Urgent
            } else if ev >= 50 || usr >= 10 {
                TicketPriority::High
            } else {
                TicketPriority::Normal
            }
        }
        "warning" => TicketPriority::Normal,
        "info" | "debug" => TicketPriority::Low,
        _ => TicketPriority::Normal,
    }
}

/// Map a normalized Sentry `ExternalItem` into Checklist Draft ticket fields (§4.2).
pub(crate) fn map_sentry_item_to_draft(
    item: &ExternalItem,
    link: &LinkMappingConfig,
) -> MappedDraftFields {
    let issue = parse_raw::<SentryIssue>(item.raw_payloads.get("issue"));
    let event = parse_raw::<SentryEvent>(item.raw_payloads.get("recommended_event"))
        .or_else(|| parse_raw::<SentryEvent>(item.raw_payloads.get("latest_event")));
    let title = build_sentry_title(item, issue.as_ref(), event.as_ref());
    let priority = resolve_priority(item, issue.as_ref(), link);
    let starter_fields = build_starter_fields(item, issue.as_ref(), event.as_ref());
    let tags = build_tags(item, link);
    MappedDraftFields {
        title: normalize_ticket_title(&title),
        kind: TicketKind::Bug,
        priority,
        starter_fields,
        tags,
    }
}

fn parse_raw<T: serde::de::DeserializeOwned>(raw: Option<&Value>) -> Option<T> {
    raw.and_then(|val| serde_json::from_value(val.clone()).ok())
}

fn build_sentry_title(
    item: &ExternalItem,
    issue: Option<&SentryIssue>,
    event: Option<&SentryEvent>,
) -> String {
    let exc_type = extract_exception_type(issue, event);
    let culprit = issue
        .map(|i| i.culprit.trim())
        .filter(|c| !c.is_empty())
        .or_else(|| {
            event
                .and_then(|e| e.culprit.as_deref())
                .map(str::trim)
                .filter(|c| !c.is_empty())
        });
    match (exc_type, culprit) {
        (Some(kind), Some(culprit)) => format!("{kind}: {culprit}"),
        (Some(kind), None) => {
            if let Some(msg) = extract_exception_value(issue, event) {
                format!("{kind}: {msg}")
            } else {
                kind.to_owned()
            }
        }
        (None, Some(culprit)) if !item.title.contains(culprit) => {
            format!("{} ({culprit})", item.title.trim())
        }
        _ => item.title.clone(),
    }
}

fn resolve_priority(
    item: &ExternalItem,
    issue: Option<&SentryIssue>,
    link: &LinkMappingConfig,
) -> TicketPriority {
    if let Some(override_prio) = item.labels.iter().find_map(|label| {
        let lower = label.trim().to_ascii_lowercase();
        link.label_priority_overrides.get(&lower).copied()
    }) {
        return override_prio;
    }
    if let Some(issue) = issue {
        return compute_sentry_priority(
            issue.level.as_deref(),
            issue.event_count(),
            issue.user_count,
        );
    }
    item.priority_hint.unwrap_or(link.default_priority)
}

fn build_starter_fields(
    item: &ExternalItem,
    issue: Option<&SentryIssue>,
    event: Option<&SentryEvent>,
) -> BugStarterFields {
    BugStarterFields {
        reproduction: build_reproduction(event).map(|s| clamp_text(&s, REPRODUCTION_MAX_BYTES)),
        expected: None,
        actual: build_actual(item, issue, event).map(|s| clamp_text(&s, ACTUAL_MAX_BYTES)),
        platform: build_platform(issue, event).map(|s| clamp_text(&s, PLATFORM_MAX_BYTES)),
        build: build_release_env(issue, event).map(|s| clamp_text(&s, BUILD_MAX_BYTES)),
    }
}

fn build_actual(
    item: &ExternalItem,
    issue: Option<&SentryIssue>,
    event: Option<&SentryEvent>,
) -> Option<String> {
    let kind = extract_exception_type(issue, event);
    let value = extract_exception_value(issue, event);
    let text = match (kind, value) {
        (Some(k), Some(v)) => format!("{k}: {v}"),
        (Some(k), None) => k.to_owned(),
        (None, Some(v)) => v.to_owned(),
        (None, None) => item.title.trim().to_owned(),
    };
    (!text.is_empty()).then_some(text)
}

fn build_reproduction(event: Option<&SentryEvent>) -> Option<String> {
    let event = event?;
    let mut parts = Vec::new();
    let crumbs = event.breadcrumbs();
    if !crumbs.is_empty() {
        let start = crumbs.len().saturating_sub(MAX_SUMMARY_BREADCRUMBS);
        let lines: Vec<String> = crumbs[start..]
            .iter()
            .map(|c| format!("- {}", format_breadcrumb(c)))
            .collect();
        parts.push(format!("Recent breadcrumbs:\n{}", lines.join("\n")));
    }
    let frames = collect_in_app_frames(event);
    if !frames.is_empty() {
        parts.push(format!("In-app stack frames:\n{}", frames.join("\n")));
    }
    (!parts.is_empty()).then(|| parts.join("\n\n"))
}

fn collect_in_app_frames(event: &SentryEvent) -> Vec<String> {
    let mut frames: Vec<String> = event
        .exceptions()
        .into_iter()
        .filter_map(|e| e.stacktrace)
        .flat_map(|st| st.frames)
        .filter(|frame| frame.in_app)
        .map(|frame| format!("- {}", format_frame(&frame)))
        .collect();
    if frames.len() > MAX_IN_APP_FRAMES {
        frames = frames.split_off(frames.len() - MAX_IN_APP_FRAMES);
    }
    frames
}

fn build_platform(issue: Option<&SentryIssue>, event: Option<&SentryEvent>) -> Option<String> {
    let mut parts: Vec<String> = event
        .into_iter()
        .flat_map(|ev| {
            ["os", "device", "runtime", "browser"]
                .into_iter()
                .filter_map(|key| summarize_context(ev.contexts.get(key)))
        })
        .collect();
    if parts.is_empty()
        && let Some(platform) = issue
            .and_then(|i| i.platform.as_deref())
            .or_else(|| event.and_then(|e| e.platform.as_deref()))
            .map(str::trim)
            .filter(|p| !p.is_empty())
    {
        parts.push(platform.to_owned());
    }
    (!parts.is_empty()).then(|| parts.join(" / "))
}

fn summarize_context(ctx: Option<&Value>) -> Option<String> {
    let obj = ctx?.as_object()?;
    let name = obj
        .get("name")
        .or_else(|| obj.get("model"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let version = obj
        .get("version")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    Some(match version {
        Some(ver) => format!("{name} {ver}"),
        None => name.to_owned(),
    })
}

fn build_release_env(issue: Option<&SentryIssue>, event: Option<&SentryEvent>) -> Option<String> {
    let release = event
        .and_then(|e| e.release.as_ref().and_then(|r| r.version()))
        .or_else(|| issue.and_then(SentryIssue::release_version));
    let env = event.and_then(|e| e.tag("environment"));
    match (release, env) {
        (Some(rel), Some(env)) => Some(format!("{rel} ({env})")),
        (Some(rel), None) => Some(rel.to_owned()),
        (None, Some(env)) => Some(env.to_owned()),
        (None, None) => None,
    }
}

fn extract_exception_type<'a>(
    issue: Option<&'a SentryIssue>,
    event: Option<&'a SentryEvent>,
) -> Option<&'a str> {
    if let Some(t) = issue
        .and_then(|i| i.metadata.as_ref())
        .and_then(|m| m.error_type.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(t);
    }
    event
        .and_then(|e| e.entries.iter().find(|en| en.kind == "exception"))
        .and_then(|en| en.data.get("values")?.as_array()?.last())
        .and_then(|val| val.get("type")?.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn extract_exception_value<'a>(
    issue: Option<&'a SentryIssue>,
    event: Option<&'a SentryEvent>,
) -> Option<&'a str> {
    if let Some(v) = issue
        .and_then(|i| i.metadata.as_ref())
        .and_then(|m| m.value.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(v);
    }
    event
        .and_then(|e| e.entries.iter().find(|en| en.kind == "exception"))
        .and_then(|en| en.data.get("values")?.as_array()?.last())
        .and_then(|val| val.get("value")?.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn build_tags(item: &ExternalItem, link: &LinkMappingConfig) -> Vec<String> {
    let mut tags = Vec::new();
    let mut seen = BTreeSet::new();
    let source_tag = format!("source:{}", item.provider_id);
    seen.insert(source_tag.clone());
    tags.push(source_tag);
    for extra in &link.extra_tags {
        let trimmed = extra.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_owned()) {
            tags.push(trimmed.to_owned());
        }
    }
    tags
}

fn clamp_text(raw: &str, max_bytes: usize) -> String {
    truncate_utf8_bytes(raw.trim(), max_bytes).trim().to_owned()
}
