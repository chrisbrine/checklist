//! Draft ticket field mapping, brief assembly and content hashing (§4.2).

use checklist_integration_core::{
    ExternalComment, ExternalItem, ExternalItemCounts, IntegrationProviderManifest,
    IntegrationProviderRegistry, LinkMappingConfig, MappedDraftFields, TicketKind, TicketPriority,
    default_map_item_to_draft, normalize_ticket_title, render_import_header, truncate_brief_64k,
    truncate_utf8_bytes,
};
use ring::digest;
use serde_json::Value;
use time::format_description::well_known::Rfc3339;

use crate::types::SkippedAttachment;

const SENTRY_ACTUAL_MAX_BYTES: usize = 4_000;
const SENTRY_PLATFORM_MAX_BYTES: usize = 200;
const SENTRY_BUILD_MAX_BYTES: usize = 500;

/// Map `item` into Draft ticket fields using `IssueSource::map_item_to_draft` when an adapter is
/// registered in `registry`, falling back to `default_map_item_to_draft` (plus Sentry title,
/// kind, priority and starter-field mapping when the registry holds metadata-only manifests).
pub fn map_item_for_intake(
    registry: &IntegrationProviderRegistry,
    item: &ExternalItem,
    link_mapping: &LinkMappingConfig,
) -> MappedDraftFields {
    if let Ok(source) = registry.operational_source(&item.provider_id) {
        return source.map_item_to_draft(item, link_mapping);
    }
    let mut mapped = default_map_item_to_draft(item, link_mapping);
    if item.provider_id == "sentry" {
        apply_sentry_fallback(item, link_mapping, &mut mapped);
    }
    mapped
}

fn apply_sentry_fallback(
    item: &ExternalItem,
    link_mapping: &LinkMappingConfig,
    mapped: &mut MappedDraftFields,
) {
    mapped.kind = TicketKind::Bug;
    let issue = item.raw_payloads.get("issue");
    let exc_type = issue_text(issue, &["metadata", "type"]);
    let exc_value = issue_text(issue, &["metadata", "value"]);
    let culprit = issue_text(issue, &["culprit"]);
    if let Some(title) = format_sentry_title(item, exc_type, exc_value, culprit) {
        mapped.title = normalize_ticket_title(&title);
    }
    mapped.priority = resolve_sentry_priority(item, issue, link_mapping);
    populate_sentry_starter_fields(item, issue, (exc_type, exc_value), mapped);
}

fn format_sentry_title(
    item: &ExternalItem,
    exc_type: Option<&str>,
    exc_value: Option<&str>,
    culprit: Option<&str>,
) -> Option<String> {
    match (exc_type, culprit) {
        (Some(kind), Some(culprit)) => Some(format!("{kind}: {culprit}")),
        (Some(kind), None) => Some(match exc_value {
            Some(msg) => format!("{kind}: {msg}"),
            None => kind.to_owned(),
        }),
        (None, Some(culprit)) if !item.title.contains(culprit) => {
            Some(format!("{} ({culprit})", item.title.trim()))
        }
        _ => None,
    }
}

fn sentry_level_priority(level: &str, events: u64, users: u64) -> TicketPriority {
    match level.to_ascii_lowercase().as_str() {
        "fatal" if events >= 100 || users >= 25 => TicketPriority::Urgent,
        "fatal" => TicketPriority::High,
        "error" if events >= 1_000 || users >= 100 => TicketPriority::Urgent,
        "error" if events >= 50 || users >= 10 => TicketPriority::High,
        "info" | "debug" => TicketPriority::Low,
        _ => TicketPriority::Normal,
    }
}

fn resolve_sentry_priority(
    item: &ExternalItem,
    issue: Option<&Value>,
    link_mapping: &LinkMappingConfig,
) -> TicketPriority {
    if let Some(override_prio) = item.labels.iter().find_map(|label| {
        let lower = label.trim().to_ascii_lowercase();
        link_mapping.label_priority_overrides.get(&lower).copied()
    }) {
        return override_prio;
    }
    if let Some(hint) = item.priority_hint {
        return hint;
    }
    let level = issue_text(issue, &["level"]).unwrap_or("error");
    let counts = item.counts.as_ref();
    let events = counts
        .and_then(|c| c.events)
        .or_else(|| issue_u64(issue, "count"))
        .unwrap_or(0);
    let users = counts
        .and_then(|c| c.users)
        .or_else(|| issue_u64(issue, "userCount"))
        .unwrap_or(0);
    sentry_level_priority(level, events, users)
}

fn populate_sentry_starter_fields(
    item: &ExternalItem,
    issue: Option<&Value>,
    exception: (Option<&str>, Option<&str>),
    mapped: &mut MappedDraftFields,
) {
    if mapped.starter_fields.actual.is_none() {
        let actual = match exception {
            (Some(k), Some(v)) => format!("{k}: {v}"),
            (Some(k), None) => k.to_owned(),
            (None, Some(v)) => v.to_owned(),
            (None, None) => item.title.trim().to_owned(),
        };
        if !actual.is_empty() {
            mapped.starter_fields.actual = Some(
                truncate_utf8_bytes(&actual, SENTRY_ACTUAL_MAX_BYTES)
                    .trim()
                    .to_owned(),
            );
        }
    }
    if mapped.starter_fields.platform.is_none()
        && let Some(platform) = issue_text(issue, &["platform"])
    {
        mapped.starter_fields.platform = Some(
            truncate_utf8_bytes(platform, SENTRY_PLATFORM_MAX_BYTES)
                .trim()
                .to_owned(),
        );
    }
    if mapped.starter_fields.build.is_none()
        && let Some(release) =
            issue_text(issue, &["release", "version"]).or_else(|| issue_text(issue, &["release"]))
    {
        mapped.starter_fields.build = Some(
            truncate_utf8_bytes(release, SENTRY_BUILD_MAX_BYTES)
                .trim()
                .to_owned(),
        );
    }
}

fn issue_text<'a>(issue: Option<&'a Value>, path: &[&str]) -> Option<&'a str> {
    let mut cur = issue?;
    for segment in path {
        cur = cur.get(*segment)?;
    }
    cur.as_str().map(str::trim).filter(|s| !s.is_empty())
}

fn issue_u64(issue: Option<&Value>, key: &str) -> Option<u64> {
    let val = issue?.get(key)?;
    val.as_u64()
        .or_else(|| val.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
}

/// Assemble the complete Draft ticket brief: Checklist-authored `"As imported <UTC>"` header
/// (including optional counts, cross-references and skipped attachments) followed by the full
/// body, comments and timeline refs inside the mandatory untrusted-content fence capped at 64 KiB.
pub fn assemble_draft_brief(
    item: &ExternalItem,
    manifest: &IntegrationProviderManifest,
    cross_ref_citations: &[String],
    skipped_attachments: &[SkippedAttachment],
) -> String {
    let skipped_pairs: Vec<(String, _)> = skipped_attachments
        .iter()
        .map(|s| (s.filename.clone(), s.reason_code))
        .collect();
    let mut header = render_import_header(
        item,
        &manifest.display_name,
        cross_ref_citations,
        &skipped_pairs,
    );
    if let Some(counts_line) = format_counts_line(item.counts.as_ref()) {
        header.push('\n');
        header.push_str(&counts_line);
    }
    let untrusted = format_untrusted_content(item);
    truncate_brief_64k(&header, &untrusted)
}

fn format_counts_line(counts: Option<&ExternalItemCounts>) -> Option<String> {
    let counts = counts?;
    let mut parts = Vec::new();
    if let Some(events) = counts.events {
        parts.push(format!("events={events}"));
    }
    if let Some(users) = counts.users {
        parts.push(format!("users={users}"));
    }
    if let Some(last_seen) = counts.last_seen_at {
        let ts = last_seen.format(&Rfc3339).unwrap_or_default();
        if !ts.is_empty() {
            parts.push(format!("last_seen={ts}"));
        }
    }
    if let Some(reactions) = counts.reactions {
        parts.push(format!("reactions={reactions}"));
    }
    (!parts.is_empty()).then(|| format!("Counts: {}", parts.join(" · ")))
}

fn format_untrusted_content(item: &ExternalItem) -> String {
    let mut sections = Vec::new();
    let body = item.body_markdown.trim();
    if !body.is_empty() {
        sections.push(body.to_owned());
    }
    if !item.comments.is_empty() {
        sections.push(format_comments_section(item));
    }
    if !item.timeline_refs.is_empty() {
        sections.push(format_timeline_section(item));
    }
    sections.join("\n\n")
}

pub(crate) fn sort_comments(comments: &[ExternalComment]) -> Vec<&ExternalComment> {
    let mut ordered: Vec<&ExternalComment> = comments.iter().collect();
    ordered.sort_by(|a, b| {
        a.created_at
            .cmp(&b.created_at)
            .then_with(|| a.external_comment_id.cmp(&b.external_comment_id))
    });
    ordered
}

fn format_comments_section(item: &ExternalItem) -> String {
    let ordered = sort_comments(&item.comments);
    let mut lines = vec!["### Comments".to_owned()];
    for comment in ordered {
        let ts = comment.created_at.format(&Rfc3339).unwrap_or_default();
        let author = comment.author.handle.trim().trim_start_matches('@');
        let handle = if author.is_empty() { "unknown" } else { author };
        lines.push(format!(
            "#### @{handle} ({ts})\n{}",
            comment.body_markdown.trim()
        ));
    }
    lines.join("\n\n")
}

fn format_timeline_section(item: &ExternalItem) -> String {
    let mut lines = vec!["### Timeline references".to_owned()];
    for entry in &item.timeline_refs {
        let target = entry
            .external_key
            .as_deref()
            .or(entry.url.as_deref())
            .unwrap_or("(reference)");
        let actor = entry.actor.as_deref().unwrap_or("unknown");
        lines.push(format!("- {}: {target} (by @{actor})", entry.kind));
    }
    lines.join("\n")
}

/// Deterministic SHA-256 content hash for a complete `ExternalItem` stored in `external_items`.
pub fn compute_item_content_sha256(item: &ExternalItem) -> [u8; 32] {
    let mut ctx = digest::Context::new(&digest::SHA256);
    for field in [
        item.provider_id.as_str(),
        item.host.as_str(),
        item.external_scope.as_str(),
        item.external_id.as_str(),
        item.title.as_str(),
        item.body_markdown.as_str(),
        item.state_label.as_str(),
    ] {
        update_len_prefixed(&mut ctx, field.as_bytes());
    }
    for label in &item.labels {
        update_len_prefixed(&mut ctx, label.as_bytes());
    }
    for comment in &item.comments {
        update_len_prefixed(&mut ctx, comment.external_comment_id.as_bytes());
        update_len_prefixed(&mut ctx, comment.body_markdown.as_bytes());
    }
    finish_digest(ctx)
}

fn update_len_prefixed(ctx: &mut digest::Context, bytes: &[u8]) {
    ctx.update(&(bytes.len() as u64).to_be_bytes());
    ctx.update(bytes);
}

fn finish_digest(ctx: digest::Context) -> [u8; 32] {
    let hash = ctx.finish();
    let mut out = [0u8; 32];
    out.copy_from_slice(hash.as_ref());
    out
}
