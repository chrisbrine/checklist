//! Scope filtering, changed-item filtering and cursor pagination helpers for `FakeIssueSource`.

use time::OffsetDateTime;

use crate::error::SourceError;
use crate::fake::FakeItemRecord;
use crate::manifest::ProviderCategory;
use crate::model::{
    ExternalItem, ExternalItemSummary, ExternalScope, LinkFilterConfig, NormalizedExternalState,
};
use crate::source::{ChangedItemsPage, ScopePage};

pub(super) fn matches_scope_query(scope: &ExternalScope, needle: Option<&str>) -> bool {
    let Some(needle) = needle.filter(|q| !q.is_empty()) else {
        return true;
    };
    scope.canonical_id.to_ascii_lowercase().contains(needle)
        || scope.display_name.to_ascii_lowercase().contains(needle)
}

pub(super) fn collect_changed_summaries(
    records: &[FakeItemRecord],
    category: ProviderCategory,
    effective_since: Option<OffsetDateTime>,
    filters: &LinkFilterConfig,
) -> Vec<ExternalItemSummary> {
    let mut items: Vec<&ExternalItem> = records
        .iter()
        .filter(|rec| !rec.deleted_or_transferred)
        .filter(|rec| !(category == ProviderCategory::CodeHost && rec.is_pull_request))
        .map(|rec| &rec.item)
        .filter(|item| item_matches_filters(item, effective_since, filters))
        .collect();
    items.sort_by(|a, b| {
        a.updated_at
            .cmp(&b.updated_at)
            .then_with(|| a.external_id.cmp(&b.external_id))
    });
    items.into_iter().map(summarize_item).collect()
}

fn item_matches_filters(
    item: &ExternalItem,
    effective_since: Option<OffsetDateTime>,
    filters: &LinkFilterConfig,
) -> bool {
    if !filters.include_closed && item.normalized_state != NormalizedExternalState::Open {
        return false;
    }
    if let Some(since) = effective_since
        && item.updated_at < since
    {
        return false;
    }
    if !filters.labels.is_empty() && !has_all_labels(&item.labels, &filters.labels) {
        return false;
    }
    if !filters.environments.is_empty()
        && !matches_payload_field(item, "environment", &filters.environments)
    {
        return false;
    }
    if !filters.levels.is_empty() && !matches_payload_field(item, "level", &filters.levels) {
        return false;
    }
    true
}

fn has_all_labels(have: &[String], required: &[String]) -> bool {
    required
        .iter()
        .all(|req| have.iter().any(|label| label.eq_ignore_ascii_case(req)))
}

fn matches_payload_field(item: &ExternalItem, field: &str, allowed: &[String]) -> bool {
    let value = item
        .raw_payloads
        .values()
        .find_map(|blob| blob.get(field).and_then(serde_json::Value::as_str));
    value.is_some_and(|val| allowed.iter().any(|entry| entry.eq_ignore_ascii_case(val)))
}

fn summarize_item(item: &ExternalItem) -> ExternalItemSummary {
    ExternalItemSummary {
        external_id: item.external_id.clone(),
        external_key: item.external_key.clone(),
        short_ref: item.short_ref.clone(),
        url: item.url.clone(),
        title: item.title.clone(),
        normalized_state: item.normalized_state,
        state_label: item.state_label.clone(),
        created_at: item.created_at,
        updated_at: item.updated_at,
        regression_of_resolved: item.regression_of_resolved,
    }
}

pub(super) fn paginate_scopes(
    scopes: Vec<ExternalScope>,
    offset: usize,
    page_size: usize,
) -> ScopePage {
    let total = scopes.len();
    let slice: Vec<ExternalScope> = scopes.into_iter().skip(offset).take(page_size).collect();
    let next_offset = offset.saturating_add(slice.len());
    let has_more = next_offset < total;
    ScopePage {
        scopes: slice,
        next_cursor: has_more.then(|| next_offset.to_string()),
        has_more,
    }
}

pub(super) fn paginate_items(
    summaries: Vec<ExternalItemSummary>,
    offset: usize,
    page_size: usize,
    etag: Option<String>,
) -> ChangedItemsPage {
    let total = summaries.len();
    let high_water_updated_at = summaries.iter().map(|item| item.updated_at).max();
    let slice: Vec<ExternalItemSummary> =
        summaries.into_iter().skip(offset).take(page_size).collect();
    let next_offset = offset.saturating_add(slice.len());
    let has_more = next_offset < total;
    ChangedItemsPage {
        items: slice,
        next_cursor: has_more.then(|| next_offset.to_string()),
        has_more,
        not_modified: false,
        etag,
        high_water_updated_at,
    }
}

pub(super) fn parse_offset(cursor: Option<&str>) -> Result<usize, SourceError> {
    let Some(raw) = cursor else {
        return Ok(0);
    };
    raw.parse::<usize>().map_err(|_| SourceError::InvalidInput {
        field: "cursor",
        message: format!("invalid numeric cursor: {raw}"),
    })
}

pub(super) fn clamp_limit(limit: u32, default_page_size: u32) -> usize {
    let effective = if limit == 0 {
        default_page_size
    } else {
        limit.min(default_page_size)
    };
    usize::try_from(effective.max(1)).unwrap_or(1)
}
