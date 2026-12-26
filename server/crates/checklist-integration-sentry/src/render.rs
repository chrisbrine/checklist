//! Structured Markdown rendering of Sentry issues and latest/recommended events for `body_markdown`.

use std::fmt::Write;

use serde_json::Value;

use crate::api::event::{SentryBreadcrumb, SentryEvent, SentryExceptionValue, SentryStackFrame};
use crate::api::issue::SentryIssue;

/// Render complete untrusted Markdown body from Sentry issue + recommended/latest events.
pub(crate) fn render_sentry_body(
    issue: &SentryIssue,
    recommended: Option<&SentryEvent>,
    latest: Option<&SentryEvent>,
) -> String {
    let mut out = String::new();
    write_issue_summary(&mut out, issue, recommended, latest);
    let primary = recommended.or(latest);
    if let Some(event) = primary {
        write_event_sections(&mut out, event);
    }
    if let (Some(rec), Some(lat)) = (recommended, latest)
        && rec.canonical_id() != lat.canonical_id()
    {
        write_secondary_event_summary(&mut out, lat);
    }
    out.trim_end().to_owned()
}

fn write_issue_summary(
    out: &mut String,
    issue: &SentryIssue,
    recommended: Option<&SentryEvent>,
    latest: Option<&SentryEvent>,
) {
    let level = issue.level.as_deref().unwrap_or("error");
    let platform = issue.platform.as_deref().unwrap_or("unknown");
    let events = issue
        .event_count()
        .map_or_else(|| "unknown".to_owned(), |n| n.to_string());
    let users = issue
        .user_count
        .map_or_else(|| "unknown".to_owned(), |n| n.to_string());
    let _ = writeln!(out, "## Issue Summary");
    let _ = writeln!(out, "- Short ID: {}", issue.short_id);
    let _ = writeln!(
        out,
        "- Level: {level} · Status: {} · Platform: {platform}",
        issue.status
    );
    if !issue.culprit.trim().is_empty() {
        let _ = writeln!(out, "- Culprit: {}", issue.culprit.trim());
    }
    let _ = writeln!(out, "- Events: {events} · Users: {users}");
    if let Some(release) = issue.release_version() {
        let _ = writeln!(out, "- Release: {release}");
    }
    if let Some(rec_id) = recommended.and_then(SentryEvent::canonical_id) {
        let _ = writeln!(out, "- Recommended event: {rec_id}");
    }
    if let Some(lat_id) = latest.and_then(SentryEvent::canonical_id) {
        let _ = writeln!(out, "- Latest event: {lat_id}");
    }
    out.push('\n');
}

fn write_event_sections(out: &mut String, event: &SentryEvent) {
    let exceptions = event.exceptions();
    if !exceptions.is_empty() {
        write_exceptions(out, &exceptions);
    } else if let Some(msg) = event.message.as_deref().or(event.title.as_deref())
        && !msg.trim().is_empty()
    {
        let _ = writeln!(out, "## Event Message\n{}\n", msg.trim());
    }
    let breadcrumbs = event.breadcrumbs();
    if !breadcrumbs.is_empty() {
        write_breadcrumbs(out, &breadcrumbs);
    }
    if !event.contexts.is_empty() {
        write_contexts(out, event);
    }
    if !event.tags.is_empty() {
        write_tags(out, event);
    }
    write_user_and_request(out, event);
}

fn write_exceptions(out: &mut String, exceptions: &[SentryExceptionValue]) {
    let _ = writeln!(out, "## Exceptions & Stack Trace");
    for exc in exceptions {
        let kind = exc.error_type.as_deref().unwrap_or("Exception");
        let val = exc.value.as_deref().unwrap_or_default();
        let _ = writeln!(out, "### {kind}: {val}");
        let frames = exc
            .stacktrace
            .as_ref()
            .map(|trace| trace.frames.as_slice())
            .unwrap_or(&[]);
        for frame in frames {
            let _ = writeln!(out, "- {}", format_frame(frame));
        }
        out.push('\n');
    }
}

pub(crate) fn format_frame(frame: &SentryStackFrame) -> String {
    let file = frame
        .filename
        .as_deref()
        .or(frame.abs_path.as_deref())
        .unwrap_or("<unknown>");
    let func = frame.function.as_deref().unwrap_or("<anonymous>");
    let marker = if frame.in_app { "[in-app] " } else { "" };
    match (frame.line_no, frame.col_no) {
        (Some(line), Some(col)) => format!("{marker}{file}:{line}:{col} in {func}"),
        (Some(line), None) => format!("{marker}{file}:{line} in {func}"),
        _ => format!("{marker}{file} in {func}"),
    }
}

fn write_breadcrumbs(out: &mut String, breadcrumbs: &[SentryBreadcrumb]) {
    let _ = writeln!(out, "## Breadcrumbs");
    for crumb in breadcrumbs {
        let _ = writeln!(out, "- {}", format_breadcrumb(crumb));
    }
    out.push('\n');
}

pub(crate) fn format_breadcrumb(crumb: &SentryBreadcrumb) -> String {
    let ts = crumb.timestamp.as_deref().unwrap_or("-");
    let cat = crumb
        .category
        .as_deref()
        .or(crumb.kind.as_deref())
        .unwrap_or("default");
    let lvl = crumb.level.as_deref().unwrap_or("info");
    let msg = crumb.message.as_deref().unwrap_or_default().trim();
    let data = crumb
        .data
        .as_ref()
        .filter(|v| !v.is_null())
        .map(Value::to_string)
        .unwrap_or_default();
    if msg.is_empty() && !data.is_empty() {
        format!("[{ts}] ({cat}/{lvl}) {data}")
    } else if !data.is_empty() {
        format!("[{ts}] ({cat}/{lvl}) {msg} {data}")
    } else {
        format!("[{ts}] ({cat}/{lvl}) {msg}")
    }
}

fn write_contexts(out: &mut String, event: &SentryEvent) {
    let _ = writeln!(out, "## Contexts");
    for (name, val) in &event.contexts {
        let _ = writeln!(out, "- {name}: {val}");
    }
    out.push('\n');
}

fn write_tags(out: &mut String, event: &SentryEvent) {
    let _ = writeln!(out, "## Tags");
    for tag in &event.tags {
        let _ = writeln!(out, "- {}: {}", tag.key, tag.value);
    }
    out.push('\n');
}

fn write_user_and_request(out: &mut String, event: &SentryEvent) {
    if let Some(user) = &event.user
        && !user.is_null()
    {
        let _ = writeln!(out, "## User\n{user}\n");
    }
    if let Some(request) = event.request_entry()
        && !request.is_null()
    {
        let _ = writeln!(out, "## Request\n{request}\n");
    }
}

fn write_secondary_event_summary(out: &mut String, latest: &SentryEvent) {
    let _ = writeln!(out, "## Latest Event Snapshot");
    if let Some(id) = latest.canonical_id() {
        let _ = writeln!(out, "- Event ID: {id}");
    }
    if let Some(created) = latest.date_created.as_deref() {
        let _ = writeln!(out, "- Date: {created}");
    }
    if let Some(culprit) = latest.culprit.as_deref().filter(|c| !c.trim().is_empty()) {
        let _ = writeln!(out, "- Culprit: {culprit}");
    }
    if let Some(rel) = latest.release.as_ref().and_then(|r| r.version()) {
        let _ = writeln!(out, "- Release: {rel}");
    }
    if let Some(env) = latest.tag("environment") {
        let _ = writeln!(out, "- Environment: {env}");
    }
    out.push('\n');
}
