//! Scope paging and incremental changed-items conformance checks (§1.6 #2–#3).

use std::collections::BTreeSet;

use crate::conformance::{ConformanceFailure, ConformanceScenario, ensure};
use crate::manifest::ProviderCategory;
use crate::model::{LinkCursorState, LinkFilterConfig};
use crate::source::{ChangedItemsRequest, IssueSource};

const SCOPE_CHECK: &str = "scope_paging";
const ITEMS_CHECK: &str = "changed_items_paging_overlap_etag_and_pr_exclusion";

pub(super) async fn check_scope_paging(
    source: &dyn IssueSource,
    scenario: &ConformanceScenario,
) -> Result<(), ConformanceFailure> {
    let seen = page_all_scopes(source, scenario).await?;
    ensure(
        seen.len() >= scenario.expected_min_scopes,
        SCOPE_CHECK,
        format!(
            "expected at least {} scopes, saw {}",
            scenario.expected_min_scopes,
            seen.len()
        ),
    )?;
    if let Some(query) = &scenario.scope_query {
        let filtered = source
            .list_scopes(
                &scenario.ctx,
                &scenario.valid_credential,
                Some(query),
                None,
                10,
            )
            .await
            .map_err(|err| {
                ConformanceFailure::new(SCOPE_CHECK, format!("filtered list_scopes failed: {err}"))
            })?;
        ensure(
            !filtered.scopes.is_empty(),
            SCOPE_CHECK,
            format!("scope query '{query}' returned zero scopes"),
        )?;
    }
    Ok(())
}

async fn page_all_scopes(
    source: &dyn IssueSource,
    scenario: &ConformanceScenario,
) -> Result<BTreeSet<String>, ConformanceFailure> {
    let mut cursor: Option<String> = None;
    let mut seen = BTreeSet::new();
    for _ in 0..100 {
        let page = source
            .list_scopes(
                &scenario.ctx,
                &scenario.valid_credential,
                None,
                cursor.as_deref(),
                1,
            )
            .await
            .map_err(|err| {
                ConformanceFailure::new(SCOPE_CHECK, format!("list_scopes failed: {err}"))
            })?;
        seen.extend(page.scopes.into_iter().map(|scope| scope.canonical_id));
        if !page.has_more {
            ensure(
                page.next_cursor.is_none(),
                SCOPE_CHECK,
                "terminal scope page returned next_cursor",
            )?;
            return Ok(seen);
        }
        cursor = Some(page.next_cursor.ok_or_else(|| {
            ConformanceFailure::new(SCOPE_CHECK, "has_more=true scope page missing next_cursor")
        })?);
    }
    Err(ConformanceFailure::new(
        SCOPE_CHECK,
        "scope pagination did not terminate",
    ))
}

pub(super) async fn check_changed_items(
    source: &dyn IssueSource,
    scenario: &ConformanceScenario,
) -> Result<(), ConformanceFailure> {
    let seen = page_all_changed_items(source, scenario, &scenario.cursor_before_overlap).await?;
    for expected in &scenario.expected_changed_ids {
        ensure(
            seen.contains(expected),
            ITEMS_CHECK,
            format!("expected changed item '{expected}' missing from paged results {seen:?}"),
        )?;
    }
    if source.manifest().category == ProviderCategory::CodeHost {
        ensure_no_pr_leaked(&seen, &scenario.excluded_pr_ids)?;
    }
    check_overlap_rewind(source, scenario, &seen).await?;
    check_conditional_etag(source, scenario).await
}

fn ensure_no_pr_leaked(
    seen: &BTreeSet<String>,
    excluded_pr_ids: &[String],
) -> Result<(), ConformanceFailure> {
    for pr_id in excluded_pr_ids {
        ensure(
            !seen.contains(pr_id),
            ITEMS_CHECK,
            format!("pull request '{pr_id}' leaked into code_host changed items"),
        )?;
    }
    Ok(())
}

async fn page_all_changed_items(
    source: &dyn IssueSource,
    scenario: &ConformanceScenario,
    initial_cursor: &LinkCursorState,
) -> Result<BTreeSet<String>, ConformanceFailure> {
    let mut cursor = initial_cursor.clone();
    let filters = LinkFilterConfig::default();
    let mut seen = BTreeSet::new();
    for _ in 0..100 {
        let request = ChangedItemsRequest {
            scope: &scenario.primary_scope,
            cursor: &cursor,
            filters: &filters,
            limit: 1,
        };
        let page = source
            .list_changed_items(&scenario.ctx, &scenario.valid_credential, request)
            .await
            .map_err(|err| {
                ConformanceFailure::new(ITEMS_CHECK, format!("list_changed_items failed: {err}"))
            })?;
        seen.extend(page.items.into_iter().map(|item| item.external_id));
        if !page.has_more {
            return Ok(seen);
        }
        cursor.opaque_cursor = Some(page.next_cursor.ok_or_else(|| {
            ConformanceFailure::new(ITEMS_CHECK, "has_more=true item page missing next_cursor")
        })?);
    }
    Err(ConformanceFailure::new(
        ITEMS_CHECK,
        "changed-items pagination did not terminate",
    ))
}

async fn check_overlap_rewind(
    source: &dyn IssueSource,
    scenario: &ConformanceScenario,
    first_pass: &BTreeSet<String>,
) -> Result<(), ConformanceFailure> {
    let Some(base_ts) = scenario.cursor_before_overlap.since_timestamp else {
        return Ok(());
    };
    let overlap_cursor = LinkCursorState {
        since_timestamp: Some(base_ts),
        opaque_cursor: None,
        etag: None,
    };
    ensure(
        overlap_cursor.effective_since() < Some(base_ts),
        ITEMS_CHECK,
        "LinkCursorState::effective_since did not rewind by overlap window",
    )?;
    let second_pass = page_all_changed_items(source, scenario, &overlap_cursor).await?;
    ensure(
        first_pass.is_subset(&second_pass),
        ITEMS_CHECK,
        "cursor overlap pass missed items",
    )
}

async fn check_conditional_etag(
    source: &dyn IssueSource,
    scenario: &ConformanceScenario,
) -> Result<(), ConformanceFailure> {
    if !source.manifest().capabilities.conditional_etag {
        return Ok(());
    }
    let Some(etag_cursor) = &scenario.etag_cursor else {
        return Ok(());
    };
    let filters = LinkFilterConfig::default();
    let request = ChangedItemsRequest {
        scope: &scenario.primary_scope,
        cursor: etag_cursor,
        filters: &filters,
        limit: 10,
    };
    let page = source
        .list_changed_items(&scenario.ctx, &scenario.valid_credential, request)
        .await
        .map_err(|err| {
            ConformanceFailure::new(ITEMS_CHECK, format!("ETag 304 check failed: {err}"))
        })?;
    ensure(
        page.not_modified && page.items.is_empty(),
        ITEMS_CHECK,
        "conditional ETag cursor did not return not_modified=true with empty items",
    )
}
