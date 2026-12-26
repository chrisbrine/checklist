//! Bounded response projection for `external_item_get` (`CL-755`).

use checklist_integration_core::{
    ExternalComment, ExternalItem, ExternalVisibility, NormalizedExternalState, ProviderCategory,
    truncate_utf8_bytes,
};
use checklist_store_integrations::ExternalItemRecord;

use crate::external_items::types::{
    ExternalItemAttachmentRefView, ExternalItemCoordsView, ExternalItemGetResult,
    ExternalItemLiveView,
};

const MAX_LIVE_ITEMS: usize = 50;
const MAX_BODY_BYTES: usize = 24 * 1024;
const MAX_COMMENTS_BYTES: usize = 20 * 1024;
const MAX_RAW_EXCERPT_BYTES: usize = 16 * 1024;

pub(super) fn bound_live_view(item: &ExternalItem) -> (ExternalItemLiveView, bool) {
    let (body_markdown, mut truncated) = bound_str(&item.body_markdown, MAX_BODY_BYTES);
    let (comments, comments_trunc) = bound_comments(&item.comments);
    truncated |= comments_trunc;
    let timeline_refs = item
        .timeline_refs
        .iter()
        .take(MAX_LIVE_ITEMS)
        .cloned()
        .collect();
    let external_attachments = item
        .attachments
        .iter()
        .take(MAX_LIVE_ITEMS)
        .cloned()
        .collect();
    if item.timeline_refs.len() > MAX_LIVE_ITEMS || item.attachments.len() > MAX_LIVE_ITEMS {
        truncated = true;
    }
    let raw_payload_keys: Vec<String> = item.raw_payloads.keys().cloned().collect();
    let (raw_payload_excerpt, raw_trunc) = build_raw_excerpt(item);
    truncated |= raw_trunc;
    let view = ExternalItemLiveView {
        title: item.title.clone(),
        body_markdown,
        author: item.author.clone(),
        assignees: item.assignees.clone(),
        labels: item.labels.clone(),
        milestone: item.milestone.clone(),
        issue_type: item.issue_type.clone(),
        created_at: item.created_at,
        updated_at: item.updated_at,
        observed_at: item.observed_at,
        comments,
        timeline_refs,
        external_attachments,
        raw_payload_keys,
        raw_payload_excerpt,
    };
    (view, truncated)
}

fn bound_comments(comments: &[ExternalComment]) -> (Vec<ExternalComment>, bool) {
    let ordered = crate::assemble::sort_comments(comments);
    let mut out = Vec::new();
    let mut used = 0usize;
    let mut truncated = ordered.len() > MAX_LIVE_ITEMS;
    for comment in ordered.into_iter().take(MAX_LIVE_ITEMS) {
        let remaining = MAX_COMMENTS_BYTES.saturating_sub(used);
        if remaining == 0 {
            truncated = true;
            break;
        }
        let (body, cut) = bound_str(&comment.body_markdown, remaining);
        used = used.saturating_add(body.len());
        truncated |= cut;
        let mut copy = comment.clone();
        copy.body_markdown = body;
        out.push(copy);
    }
    (out, truncated)
}

fn build_raw_excerpt(item: &ExternalItem) -> (Option<String>, bool) {
    if item.raw_payloads.is_empty() {
        return (None, false);
    }
    match serde_json::to_string(&item.raw_payloads) {
        Ok(encoded) => {
            let (excerpt, cut) = bound_str(&encoded, MAX_RAW_EXCERPT_BYTES);
            (Some(excerpt), cut)
        }
        Err(_) => (None, true),
    }
}

pub(super) fn bound_str(text: &str, max_bytes: usize) -> (String, bool) {
    if text.len() <= max_bytes {
        return (text.to_owned(), false);
    }
    (truncate_utf8_bytes(text, max_bytes).to_owned(), true)
}

fn resolve_state_label(raw: &str, state: NormalizedExternalState) -> String {
    if raw.trim().is_empty() {
        state.default_label().to_owned()
    } else {
        raw.to_owned()
    }
}

pub(super) fn build_stored_result(
    record: ExternalItemRecord,
    display: (String, ProviderCategory),
    attachments: Vec<ExternalItemAttachmentRefView>,
    (snapshot_excerpt, truncated): (Option<String>, bool),
) -> ExternalItemGetResult {
    let mut result = build_base_result(record, display, attachments);
    result.snapshot_excerpt = snapshot_excerpt;
    result.truncated = truncated;
    result
}

pub(super) fn build_refreshed_result(
    record: ExternalItemRecord,
    display: (String, ProviderCategory),
    attachments: Vec<ExternalItemAttachmentRefView>,
    (item, live, truncated): (ExternalItem, ExternalItemLiveView, bool),
) -> ExternalItemGetResult {
    let visibility = if item.visibility == ExternalVisibility::Unknown {
        record.visibility
    } else {
        item.visibility
    };
    let mut result = build_base_result(record, display, attachments);
    result.coords.external_key = item.external_key;
    result.coords.short_ref = item.short_ref;
    result.coords.url = item.url;
    result.normalized_state = item.normalized_state.project_ref_state();
    result.state_label = resolve_state_label(&item.state_label, item.normalized_state);
    result.visibility = visibility;
    result.counts = item.counts.or(result.counts);
    result.last_external_updated_at = Some(item.updated_at);
    result.observed_at = item.observed_at;
    result.last_error_code = None;
    result.live = Some(live);
    result.refreshed = true;
    result.truncated = truncated;
    result
}

fn build_base_result(
    record: ExternalItemRecord,
    (provider_name, category): (String, ProviderCategory),
    attachments: Vec<ExternalItemAttachmentRefView>,
) -> ExternalItemGetResult {
    ExternalItemGetResult {
        external_item_id: record.id,
        coords: ExternalItemCoordsView {
            project_id: record.project_id,
            task_id: record.task_id,
            link_id: record.link_id,
            provider_id: record.identity.provider_id,
            host: record.identity.host,
            external_scope: record.identity.external_scope,
            external_id: record.identity.external_id,
            external_key: record.external_key,
            short_ref: record.short_ref,
            url: record.url,
        },
        provider_name,
        category,
        relation: record.relation_kind,
        disposition: record.disposition,
        normalized_state: record.normalized_state.project_ref_state(),
        state_label: record.state_label,
        visibility: record.visibility,
        counts: record.counts,
        first_retrieved_at: record.first_retrieved_at,
        last_external_updated_at: record.last_external_updated_at,
        observed_at: record.observed_at,
        latest_activity_summary: record.latest_activity_summary,
        last_error_code: record.last_error_code,
        snapshot_attachment_id: record.snapshot_attachment_id,
        attachments,
        snapshot_excerpt: None,
        live: None,
        refreshed: false,
        truncated: false,
    }
}
