//! Draft ticket field mapping, brief assembly and content hashing (§4.2).

use checklist_integration_core::{
    ExternalComment, ExternalItem, ExternalItemCounts, IntegrationProviderManifest,
    IntegrationProviderRegistry, LinkMappingConfig, MappedDraftFields, TicketKind,
    default_map_item_to_draft, normalize_ticket_title, render_import_header, truncate_brief_64k,
};
use ring::digest;
use serde_json::Value;
use time::format_description::well_known::Rfc3339;

use crate::types::SkippedAttachment;

/// Map `item` into Draft ticket fields using `IssueSource::map_item_to_draft` when an adapter is
/// registered in `registry`, falling back to `default_map_item_to_draft` (plus Sentry title/kind
/// normalization when the registry holds metadata-only manifests).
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
        apply_sentry_fallback(item, &mut mapped);
    }
    mapped
}

fn apply_sentry_fallback(item: &ExternalItem, mapped: &mut MappedDraftFields) {
    mapped.kind = TicketKind::Bug;
    let Some(issue) = item.raw_payloads.get("issue") else {
        return;
    };
    let exc_type = issue
        .get("metadata")
        .and_then(|m| m.get("type"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let culprit = issue
        .get("culprit")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let (Some(kind), Some(culprit)) = (exc_type, culprit) {
        mapped.title = normalize_ticket_title(&format!("{kind}: {culprit}"));
    }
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
