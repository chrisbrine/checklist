//! Scope paging and incremental changed-items conformance checks (§1.6 #2–#3).

use std::collections::BTreeSet;

use crate::conformance::{ConformanceFailure, ConformanceScenario, ensure, list_changed_page};
use crate::manifest::ProviderCategory;
use crate::model::LinkCursorState;
use crate::source::IssueSource;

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
            "expected >= {} scopes, saw {}",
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
            .map_err(ConformanceFailure::wrap(
                SCOPE_CHECK,
                "filtered list_scopes",
            ))?;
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
    let (mut cursor, mut seen) = (None::<String>, BTreeSet::new());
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
            .map_err(ConformanceFailure::wrap(SCOPE_CHECK, "list_scopes"))?;
        seen.extend(page.scopes.into_iter().map(|s| s.canonical_id));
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
        for pr_id in &scenario.excluded_pr_ids {
            ensure(
                !seen.contains(pr_id),
                ITEMS_CHECK,
                format!("pull request '{pr_id}' leaked into code_host changed items"),
            )?;
        }
    }
    if let Some(base_ts) = scenario.cursor_before_overlap.since_timestamp {
        let overlap = LinkCursorState {
            since_timestamp: Some(base_ts),
            opaque_cursor: None,
            etag: None,
        };
        ensure(
            overlap.effective_since() < Some(base_ts),
            ITEMS_CHECK,
            "LinkCursorState::effective_since did not rewind by overlap window",
        )?;
        let second_pass = page_all_changed_items(source, scenario, &overlap).await?;
        ensure(
            seen.is_subset(&second_pass),
            ITEMS_CHECK,
            "cursor overlap pass missed items",
        )?;
    }
    check_conditional_etag(source, scenario).await
}

async fn page_all_changed_items(
    source: &dyn IssueSource,
    scenario: &ConformanceScenario,
    initial_cursor: &LinkCursorState,
) -> Result<BTreeSet<String>, ConformanceFailure> {
    let (mut cursor, mut seen) = (initial_cursor.clone(), BTreeSet::new());
    for _ in 0..100 {
        let page = list_changed_page(source, scenario, &scenario.primary_scope, &cursor, 1)
            .await
            .map_err(ConformanceFailure::wrap(ITEMS_CHECK, "list_changed_items"))?;
        seen.extend(page.items.into_iter().map(|i| i.external_id));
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

async fn check_conditional_etag(
    source: &dyn IssueSource,
    scenario: &ConformanceScenario,
) -> Result<(), ConformanceFailure> {
    if !source.manifest().capabilities.conditional_etag {
        return Ok(());
    }
    let etag_cursor = scenario.etag_cursor.as_ref().ok_or_else(|| {
        ConformanceFailure::new(
            ITEMS_CHECK,
            "capabilities.conditional_etag is true but scenario.etag_cursor is None",
        )
    })?;
    let page = list_changed_page(source, scenario, &scenario.primary_scope, etag_cursor, 10)
        .await
        .map_err(ConformanceFailure::wrap(ITEMS_CHECK, "ETag 304 check"))?;
    ensure(
        page.not_modified && page.items.is_empty(),
        ITEMS_CHECK,
        "conditional ETag cursor did not return not_modified=true with empty items",
    )
}
