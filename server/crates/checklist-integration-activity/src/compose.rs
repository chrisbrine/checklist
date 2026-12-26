//! Bounded 16 KiB external activity note composer keeping ALL external text
//! strictly inside the untrusted-content fence (`CL-750`, §6.3, §8.1).

use checklist_integration_core::{
    ACTIVITY_NOTE_MAX_BYTES, NormalizedExternalState, build_untrusted_block,
    truncate_activity_note_16k, truncate_utf8_bytes,
};
use time::format_description::well_known::Rfc3339;
use time::{OffsetDateTime, UtcOffset};

use crate::model::{CountJump, ExternalActivityChanges, LabelChanges, StateChange};
use crate::snapshot::SNAPSHOT_FILENAME;

const SUMMARY_MAX_BYTES: usize = 256;
const HEADER_KEY_MAX_BYTES: usize = 160;

/// Composed bounded external activity note plus concise trusted one-line summary.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ComposedActivityNote {
    pub body: String,
    pub summary: String,
    pub truncated: bool,
}

/// Compose ONE bounded (≤ 16 KiB) activity note covering one or more changed external items
/// linked to the same open ticket during a single check run (§6.3).
pub fn compose_multi_item_activity_note(
    items: &[(&str, &ExternalActivityChanges)],
    snapshot_attachment_ids: &[(String, String)],
) -> ComposedActivityNote {
    let header = render_trusted_header(items, snapshot_attachment_ids);
    let untrusted = render_untrusted_payload(items);
    let summary = render_one_line_summary(items);
    let full = join_header_and_block(&header, &build_untrusted_block(&untrusted));
    if full.len() <= ACTIVITY_NOTE_MAX_BYTES {
        return ComposedActivityNote {
            body: full,
            summary,
            truncated: false,
        };
    }
    let body = truncate_activity_note_16k(&header, &untrusted);
    ComposedActivityNote {
        body,
        summary,
        truncated: true,
    }
}

fn join_header_and_block(header: &str, block: &str) -> String {
    let trimmed = header.trim_end();
    if trimmed.is_empty() {
        block.to_owned()
    } else {
        format!("{trimmed}\n\n{block}")
    }
}

fn render_trusted_header(
    items: &[(&str, &ExternalActivityChanges)],
    snapshot_attachment_ids: &[(String, String)],
) -> String {
    let mut lines = Vec::new();
    for (provider_name, changes) in items {
        let provider = sanitize_single_line(provider_name, 64);
        let key = sanitize_single_line(&changes.external_key, HEADER_KEY_MAX_BYTES);
        let observed = format_utc_minute(changes.observed_at);
        let updated = changes.updated_at.format(&Rfc3339).unwrap_or_default();
        let change_desc = describe_item_changes(changes);
        lines.push(format!("External update on {provider} · {key}"));
        lines.push(format!("Observed: {observed} · Updated: {updated}"));
        lines.push(format!("Changes: {change_desc}"));
    }
    for (key, attachment_id) in snapshot_attachment_ids {
        let safe_key = sanitize_single_line(key, HEADER_KEY_MAX_BYTES);
        let safe_id = sanitize_single_line(attachment_id, 128);
        lines.push(format!(
            "Updated snapshot ({safe_key}): {SNAPSHOT_FILENAME} (attachment_id: {safe_id})"
        ));
    }
    lines.join("\n")
}

fn render_one_line_summary(items: &[(&str, &ExternalActivityChanges)]) -> String {
    let joined = items
        .iter()
        .map(|(_, changes)| describe_item_changes(changes))
        .collect::<Vec<_>>()
        .join("; ");
    let raw = format!("External update: {joined}");
    truncate_utf8_bytes(&raw, SUMMARY_MAX_BYTES)
        .trim_end()
        .to_owned()
}

fn describe_item_changes(changes: &ExternalActivityChanges) -> String {
    let mut parts = Vec::new();
    if let Some(state) = &changes.state_change {
        parts.push(describe_state_change(state));
    }
    if !changes.new_comments.is_empty() {
        let count = changes.new_comments.len();
        let noun = if count == 1 { "comment" } else { "comments" };
        parts.push(format!("{count} new {noun}"));
    }
    if let Some(labels) = &changes.label_changes {
        parts.push(describe_label_counts(labels));
    }
    if let Some(jump) = &changes.count_jump {
        parts.push(describe_count_jump(jump));
    }
    if parts.is_empty() {
        "updated externally".to_owned()
    } else {
        parts.join(", ")
    }
}

fn describe_state_change(state: &StateChange) -> String {
    let from = state_slug(state.from);
    let to = state_slug(state.to);
    if state.regressed {
        return format!("regressed elsewhere ({from} -> {to})");
    }
    match state.to {
        NormalizedExternalState::Closed => format!("closed elsewhere ({from} -> {to})"),
        NormalizedExternalState::Resolved => format!("resolved elsewhere ({from} -> {to})"),
        NormalizedExternalState::Ignored => format!("ignored elsewhere ({from} -> {to})"),
        NormalizedExternalState::Open => format!("reopened elsewhere ({from} -> {to})"),
        NormalizedExternalState::Unknown => format!("state unavailable ({from} -> {to})"),
    }
}

const fn state_slug(state: NormalizedExternalState) -> &'static str {
    match state {
        NormalizedExternalState::Open => "open",
        NormalizedExternalState::Closed => "closed",
        NormalizedExternalState::Resolved => "resolved",
        NormalizedExternalState::Ignored => "ignored",
        NormalizedExternalState::Unknown => "unknown",
    }
}

fn describe_label_counts(labels: &LabelChanges) -> String {
    match (labels.added.len(), labels.removed.len()) {
        (a, 0) => format!("labels updated (+{a} added)"),
        (0, r) => format!("labels updated (-{r} removed)"),
        (a, r) => format!("labels updated (+{a} added, -{r} removed)"),
    }
}

fn describe_count_jump(jump: &CountJump) -> String {
    let mut metrics = Vec::new();
    if let Some(ev) = jump.events {
        metrics.push(format!("events {} -> {}", ev.previous, ev.current));
    }
    if let Some(us) = jump.users {
        metrics.push(format!("users {} -> {}", us.previous, us.current));
    }
    format!("Sentry counts jumped ({})", metrics.join(", "))
}

fn render_untrusted_payload(items: &[(&str, &ExternalActivityChanges)]) -> String {
    let multi = items.len() > 1;
    let sections: Vec<String> = items
        .iter()
        .map(|(_, changes)| render_item_untrusted_section(changes, multi))
        .collect();
    sections.join("\n\n")
}

fn render_item_untrusted_section(
    changes: &ExternalActivityChanges,
    include_heading: bool,
) -> String {
    let mut blocks = Vec::new();
    if include_heading {
        blocks.push(format!("[{}]", changes.external_key));
    }
    if let Some(state) = &changes.state_change {
        blocks.push(format_untrusted_state(state));
    }
    if let Some(labels) = &changes.label_changes {
        blocks.push(format_untrusted_labels(labels));
    }
    if let Some(jump) = &changes.count_jump {
        blocks.push(format_untrusted_counts(jump));
    }
    for comment in &changes.new_comments {
        let ts = comment.created_at.format(&Rfc3339).unwrap_or_default();
        let handle = comment.author.handle.trim().trim_start_matches('@');
        let author = if handle.is_empty() { "unknown" } else { handle };
        blocks.push(format!(
            "Comment by @{author} ({ts}):\n{}",
            comment.body_markdown.trim_end()
        ));
    }
    blocks.join("\n\n")
}

fn format_untrusted_state(state: &StateChange) -> String {
    let reason = state
        .state_reason
        .as_deref()
        .map(str::trim)
        .filter(|r| !r.is_empty())
        .map(|r| format!(" (reason: {r})"))
        .unwrap_or_default();
    format!("State: {} -> {}{reason}", state.from_label, state.to_label)
}

fn format_untrusted_labels(labels: &LabelChanges) -> String {
    let mut lines = Vec::new();
    if !labels.added.is_empty() {
        lines.push(format!("Labels added: {}", labels.added.join(", ")));
    }
    if !labels.removed.is_empty() {
        lines.push(format!("Labels removed: {}", labels.removed.join(", ")));
    }
    lines.join("\n")
}

fn format_untrusted_counts(jump: &CountJump) -> String {
    let mut parts = Vec::new();
    if let Some(ev) = jump.events {
        parts.push(format!(
            "events {} -> {} (+{})",
            ev.previous,
            ev.current,
            ev.increase()
        ));
    }
    if let Some(us) = jump.users {
        parts.push(format!(
            "users {} -> {} (+{})",
            us.previous,
            us.current,
            us.increase()
        ));
    }
    format!("Sentry counts: {}", parts.join(", "))
}

fn sanitize_single_line(raw: &str, max_bytes: usize) -> String {
    let cleaned: String = raw
        .chars()
        .map(|ch| {
            if ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}') {
                ' '
            } else {
                ch
            }
        })
        .collect();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate_utf8_bytes(&collapsed, max_bytes).trim().to_owned()
}

fn format_utc_minute(ts: OffsetDateTime) -> String {
    let utc = ts.to_offset(UtcOffset::UTC);
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02} UTC",
        utc.year(),
        u8::from(utc.month()),
        utc.day(),
        utc.hour(),
        utc.minute()
    )
}
