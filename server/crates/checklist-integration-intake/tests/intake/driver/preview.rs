//! Test driver for read-only dry-run intake preview (`§4.4`).

use std::collections::BTreeSet;

use checklist_integration_core::{ExternalItemSummary, LinkCursorState, StartMode};
use checklist_integration_intake::{FetchLinkContext, IntakeError};
use checklist_store_integrations::ExternalItemDisposition;

use super::IntakeTestService;
use super::classify::is_open;
use super::types::{DEFAULT_PREVIEW_MAX_PAGES, PreviewLinkRequest, PreviewLinkResult};

pub(super) async fn run_preview_link_intake(
    service: &IntakeTestService,
    req: &PreviewLinkRequest,
) -> Result<PreviewLinkResult, IntakeError> {
    let manifest = service
        .registry
        .require_enabled(&req.provider_id)
        .map_err(|code| IntakeError::refusal(code, "provider is disabled or unknown"))?;
    let ctx = FetchLinkContext {
        provider_id: &req.provider_id,
        scope: &req.scope,
        credential: &req.credential,
        correlation_id: &req.correlation_id,
        observed_at: req.observed_at,
    };
    let page_limit = manifest.rate_limit_hints.default_page_size.max(1);
    let max_pages = if req.max_pages == 0 {
        DEFAULT_PREVIEW_MAX_PAGES
    } else {
        req.max_pages
    };
    let mut cursor = LinkCursorState::default();
    let mut seen = BTreeSet::new();
    let mut result = PreviewLinkResult {
        matching_count: 0,
        is_lower_bound: false,
        already_imported: 0,
    };
    for page_idx in 0..max_pages {
        let page = service
            .fetcher
            .list_changed_items(ctx, &cursor, &req.filters, page_limit)
            .await?;
        count_preview_page(service, req, &page.items, &mut seen, &mut result).await?;
        if !page.has_more || page.next_cursor.is_none() {
            break;
        }
        if page_idx + 1 >= max_pages {
            result.is_lower_bound = true;
            break;
        }
        cursor.opaque_cursor = page.next_cursor;
    }
    Ok(result)
}

async fn count_preview_page(
    service: &IntakeTestService,
    req: &PreviewLinkRequest,
    items: &[ExternalItemSummary],
    seen: &mut BTreeSet<String>,
    result: &mut PreviewLinkResult,
) -> Result<(), IntakeError> {
    let cutoff = req.initial_cutoff_at.unwrap_or(req.observed_at);
    for summary in items {
        if !seen.insert(summary.external_id.clone()) || !is_open(summary.normalized_state) {
            continue;
        }
        let existing = service
            .lookup_latest_by_coords(
                (&req.provider_id, &req.scope.host, &req.scope.canonical_id),
                &summary.external_id,
            )
            .await?;
        match existing.as_ref().map(|r| r.disposition) {
            Some(ExternalItemDisposition::Imported | ExternalItemDisposition::Linked) => {
                result.already_imported += 1;
            }
            Some(
                ExternalItemDisposition::TombstonePurged | ExternalItemDisposition::SkippedOnlyNew,
            ) => {}
            _ if req.start_mode == StartMode::OnlyNew && summary.created_at <= cutoff => {}
            _ => result.matching_count += 1,
        }
    }
    Ok(())
}
