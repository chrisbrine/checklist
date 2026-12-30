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
        .filter(|rec| {
            !rec.deleted_or_transferred
                && (category != ProviderCategory::CodeHost || !rec.is_pull_request)
        })
        .map(|rec| &rec.item)
        .filter(|item| item_matches_filters(item, effective_since, filters))
        .collect();
    items.sort_by(|a, b| {
        a.updated_at
            .cmp(&b.updated_at)
            .then_with(|| a.external_id.cmp(&b.external_id))
    });
    items
        .into_iter()
        .map(|item| ExternalItemSummary {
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
        })
        .collect()
}

fn item_matches_filters(
    item: &ExternalItem,
    effective_since: Option<OffsetDateTime>,
    filters: &LinkFilterConfig,
) -> bool {
    let has_field = |field, allowed: &[String]| {
        allowed.is_empty()
            || item
                .raw_payloads
                .values()
                .find_map(|b| b.get(field).and_then(serde_json::Value::as_str))
                .is_some_and(|v| allowed.iter().any(|e| e.eq_ignore_ascii_case(v)))
    };
    (filters.include_closed || item.normalized_state == NormalizedExternalState::Open)
        && effective_since.is_none_or(|since| item.updated_at >= since)
        && filters
            .labels
            .iter()
            .all(|req| item.labels.iter().any(|l| l.eq_ignore_ascii_case(req)))
        && has_field("environment", &filters.environments)
        && has_field("level", &filters.levels)
}

fn paginate_vec<T>(
    items: Vec<T>,
    offset: usize,
    page_size: usize,
) -> (Vec<T>, Option<String>, bool) {
    let total = items.len();
    let slice: Vec<T> = items.into_iter().skip(offset).take(page_size).collect();
    let next = offset.saturating_add(slice.len());
    (
        slice,
        (next < total).then(|| next.to_string()),
        next < total,
    )
}

pub(super) fn paginate_scopes(scopes: Vec<ExternalScope>, offset: usize, size: usize) -> ScopePage {
    let (scopes, next_cursor, has_more) = paginate_vec(scopes, offset, size);
    ScopePage {
        scopes,
        next_cursor,
        has_more,
    }
}

pub(super) fn paginate_items(
    summaries: Vec<ExternalItemSummary>,
    offset: usize,
    size: usize,
    etag: Option<String>,
) -> ChangedItemsPage {
    let high_water_updated_at = summaries.iter().map(|i| i.updated_at).max();
    let (items, next_cursor, has_more) = paginate_vec(summaries, offset, size);
    ChangedItemsPage {
        items,
        next_cursor,
        has_more,
        not_modified: false,
        etag,
        high_water_updated_at,
    }
}

pub(super) fn parse_offset(cursor: Option<&str>) -> Result<usize, SourceError> {
    let Some(raw) = cursor else { return Ok(0) };
    raw.parse().map_err(|_| SourceError::InvalidInput {
        field: "cursor",
        message: format!("invalid numeric cursor: {raw}"),
    })
}

pub(super) fn clamp_limit(limit: u32, default_page_size: u32) -> usize {
    let eff = if limit == 0 {
        default_page_size
    } else {
        limit.min(default_page_size)
    };
    usize::try_from(eff.max(1)).unwrap_or(1)
}
