//! Sanitized, bounded import-header rendering for imported Draft briefs (§4.2, §8.1).

use time::format_description::well_known::Rfc3339;

use crate::error::IntegrationReasonCode;
use crate::model::ExternalItem;
use crate::text::{collapse_single_line, truncate_utf8_bytes};

const HEADER_MAX_BYTES: usize = 8_192;
const HEADER_FIELD_MAX_BYTES: usize = 256;
const HEADER_URL_MAX_BYTES: usize = 1_024;
const HEADER_LIST_MAX_ITEMS: usize = 20;
const HEADER_LIST_MAX_BYTES: usize = 1_024;
const HEADER_TRUNCATION_NOTE: &str =
    "\n[Header truncated; complete source data is attached in external-snapshot.json]";

/// Render the Checklist-authored `"As imported <UTC>"` header block (§4.2).
/// Sanitizes all untrusted metadata fields to single-line text without control characters
/// and bounds total header size so untrusted content fences and notices stay intact.
pub fn render_import_header(
    item: &ExternalItem,
    provider_name: &str,
    cross_refs: &[String],
    skipped_attachments: &[(String, IntegrationReasonCode)],
) -> String {
    let imported_at = format_utc_minute(item.observed_at);
    let created = item.created_at.format(&Rfc3339).unwrap_or_default();
    let updated = item.updated_at.format(&Rfc3339).unwrap_or_default();
    let provider = sanitize_field(provider_name, 128);
    let key = sanitize_field(&item.external_key, HEADER_FIELD_MAX_BYTES);
    let url = sanitize_field(&item.url, HEADER_URL_MAX_BYTES);
    let author = sanitize_or(&item.author.handle, HEADER_FIELD_MAX_BYTES, "unknown");
    let state = sanitize_field(&item.state_label, HEADER_FIELD_MAX_BYTES);
    let labels = format_header_list(item.labels.iter().map(String::as_str));
    let assignees = format_header_list(item.assignees.iter().filter_map(|actor| {
        let clean = sanitize_field(&actor.handle, HEADER_FIELD_MAX_BYTES);
        let handle = clean.trim_start_matches('@');
        (!handle.is_empty()).then(|| format!("@{handle}"))
    }));
    let milestone_clean = item
        .milestone
        .as_deref()
        .map(|m| sanitize_field(m, HEADER_FIELD_MAX_BYTES))
        .filter(|m| !m.is_empty());
    let milestone = milestone_clean.as_deref().unwrap_or("none");
    let mut lines = vec![
        format!("As imported {imported_at}"),
        format!("Source: {provider} · {key} ({url})"),
        format!(
            "Author: @{author} · Created: {created} · Updated: {updated} · State at import: {state}"
        ),
        format!(
            "Labels: {labels} · Assignees: {assignees} · Milestone: {milestone} · Comments: {}",
            item.comments.len()
        ),
    ];
    if !cross_refs.is_empty() {
        lines.push(format!(
            "Cross-references: {}",
            format_header_list(cross_refs.iter().map(String::as_str))
        ));
    }
    if !skipped_attachments.is_empty() {
        let skipped = format_header_list(skipped_attachments.iter().map(|(name, reason)| {
            let label = sanitize_or(name, HEADER_FIELD_MAX_BYTES, "(unnamed)");
            format!("{label} ({})", reason.as_str())
        }));
        lines.push(format!("Skipped attachments: {skipped}"));
    }
    cap_header_bytes(lines.join("\n"))
}

fn sanitize_or(raw: &str, max_bytes: usize, fallback: &str) -> String {
    let clean = sanitize_field(raw, max_bytes);
    if clean.is_empty() {
        fallback.to_owned()
    } else {
        clean
    }
}

fn sanitize_field(raw: &str, max_bytes: usize) -> String {
    let collapsed = collapse_single_line(raw);
    if collapsed.len() <= max_bytes {
        return collapsed;
    }
    let keep = max_bytes.saturating_sub(3);
    format!("{}...", truncate_utf8_bytes(&collapsed, keep).trim_end())
}

fn format_header_list<I: IntoIterator<Item = S>, S: AsRef<str>>(items: I) -> String {
    let cleaned: Vec<String> = items
        .into_iter()
        .map(|s| sanitize_field(s.as_ref(), HEADER_FIELD_MAX_BYTES))
        .filter(|s| !s.is_empty())
        .collect();
    if cleaned.is_empty() {
        return "none".to_owned();
    }
    let (mut kept, mut used) = (Vec::new(), 0);
    for item in &cleaned {
        let added = item.len() + usize::from(!kept.is_empty()) * 2;
        if kept.len() >= HEADER_LIST_MAX_ITEMS
            || (!kept.is_empty() && used + added > HEADER_LIST_MAX_BYTES)
        {
            break;
        }
        used += added;
        kept.push(item.as_str());
    }
    let remaining = cleaned.len().saturating_sub(kept.len());
    if remaining == 0 {
        kept.join(", ")
    } else {
        format!(
            "{}, (+{remaining} more in external-snapshot.json)",
            kept.join(", ")
        )
    }
}

fn cap_header_bytes(rendered: String) -> String {
    if rendered.len() <= HEADER_MAX_BYTES {
        return rendered;
    }
    let keep = HEADER_MAX_BYTES.saturating_sub(HEADER_TRUNCATION_NOTE.len());
    format!(
        "{}{HEADER_TRUNCATION_NOTE}",
        truncate_utf8_bytes(&rendered, keep).trim_end()
    )
}

fn format_utc_minute(ts: time::OffsetDateTime) -> String {
    let utc = ts.to_offset(time::UtcOffset::UTC);
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02} UTC",
        utc.year(),
        u8::from(utc.month()),
        utc.day(),
        utc.hour(),
        utc.minute()
    )
}
