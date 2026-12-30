//! Sequential single-link check execution (`docs/external-integrations.md` §3.3, §4.4–§4.5).
//!
//! Strictly holds zero database connections or locks during outbound edge HTTP calls:
//! reads link/connection state in a short query, calls `checklist-integration-edge`,
//! then opens short writes for item handoff and cursor advancement.
//!
//! Commit cursors only after coalesced activity succeeds. A partial scan keeps
//! its previous timestamp, drops the ETag and saves the next provider cursor
//! unless intake deferred items. In that case replay the original page range.
//! A saved continuation contributes a lower bound of one carried item. Missing
//! or looping continuations fail the link without losing committed counts.

mod classify;
mod items;

use checklist_integration_core::{
    ChangedItemsPage, ExternalScope, IntegrationReasonCode, LinkCursorState,
};
use checklist_integration_edge::{
    EdgeCredentialInput, EdgeExecuteRequest, EdgeOperation, EdgeOperationResult,
    metrics::{IntegrationWorkKind, IntegrationWorkOutcome, record_integration_work},
};
use checklist_store_integrations::{
    CheckRunLinkResult, ConnectionState, IntegrationLinkRecord, LinkHealthState,
};
use serde_json::json;
use time::OffsetDateTime;

use crate::error::RunnerError;
use crate::health::{
    ClassifiedFailure, apply_link_failure_health, build_edge_credential, classify_edge_failure,
    link_to_scope,
};
use crate::runner::IntegrationCheckRunner;

pub(crate) struct LinkExecState<'a> {
    pub(crate) runner: &'a IntegrationCheckRunner,
    pub(crate) run_id: &'a str,
    pub(crate) project_id: Option<&'a str>,
    pub(crate) links_total: i32,
}

pub(crate) struct LinkTarget<'a> {
    pub(crate) link: &'a IntegrationLinkRecord,
    pub(crate) scope: ExternalScope,
    pub(crate) credential: EdgeCredentialInput,
}

#[derive(Default)]
pub(crate) struct LinkTallies {
    pub(crate) new: u64,
    pub(crate) skipped: u64,
    pub(crate) carried_over: u64,
    pub(crate) high_water: Option<OffsetDateTime>,
    pub(crate) latest_etag: Option<String>,
    resume: Option<String>,
}

/// Execute one active link end-to-end with fault isolation and zero DB locks during I/O.
pub(crate) async fn execute_single_link(
    exec: &LinkExecState<'_>,
    link: &IntegrationLinkRecord,
    tallies: &mut LinkTallies,
) -> Result<CheckRunLinkResult, RunnerError> {
    exec.runner
        .wait_for_write_admission(exec.run_id, exec.project_id, exec.links_total)
        .await?;
    let credential = match load_link_credential(exec, link).await? {
        Ok(cred) => cred,
        Err(reason) => return Ok(link_result(link, tallies, Some(reason))),
    };
    let target = LinkTarget {
        link,
        scope: link_to_scope(link),
        credential,
    };
    tallies.high_water = link.cursor_state.since_timestamp;
    if let Some(failure) = run_link_pages(exec, &target, tallies).await? {
        let outcome = if failure.reason_code == IntegrationReasonCode::RateLimited {
            IntegrationWorkOutcome::RateLimited429
        } else {
            IntegrationWorkOutcome::Error
        };
        record_integration_work(&link.provider_id, IntegrationWorkKind::Intake, outcome);
        exec.runner
            .wait_for_write_admission(exec.run_id, exec.project_id, exec.links_total)
            .await?;
        apply_link_failure_health(exec.runner.store(), link, &failure).await;
        return Ok(link_result(link, tallies, Some(failure.reason_code)));
    }
    record_integration_work(
        &link.provider_id,
        IntegrationWorkKind::Intake,
        IntegrationWorkOutcome::Ok,
    );
    Ok(link_result(link, tallies, None))
}

async fn load_link_credential(
    exec: &LinkExecState<'_>,
    link: &IntegrationLinkRecord,
) -> Result<Result<EdgeCredentialInput, IntegrationReasonCode>, RunnerError> {
    let conn = exec
        .runner
        .store()
        .get_connection(&link.connection_id)
        .await?;
    if conn.state == ConnectionState::NeedsAttention {
        let reason = conn
            .reason_code
            .unwrap_or(IntegrationReasonCode::CredentialRejected);
        return Ok(Err(reason));
    }
    if conn.state == ConnectionState::Revoked {
        return Ok(Err(IntegrationReasonCode::CredentialRejected));
    }
    let Some(storage) = exec
        .runner
        .store()
        .load_connection_credential(&link.connection_id)
        .await?
    else {
        return Ok(Err(IntegrationReasonCode::CredentialRejected));
    };
    Ok(Ok(build_edge_credential(&conn, storage)))
}

async fn run_link_pages(
    exec: &LinkExecState<'_>,
    target: &LinkTarget<'_>,
    tallies: &mut LinkTallies,
) -> Result<Option<ClassifiedFailure>, RunnerError> {
    let mut cursor = target.link.cursor_state.clone();
    let mut seen = std::collections::BTreeSet::from_iter(cursor.opaque_cursor.clone());
    let max_pages = exec.runner.config().max_pages_per_link;
    let is_initial_backfill = target.link.cursor_state.since_timestamp.is_none();
    for page_idx in 0..max_pages {
        let req = build_list_request(exec, target, &cursor, page_idx);
        let page = match exec.runner.edge().execute(&req).await {
            Ok(resp) => extract_changed_page(resp.result)?,
            Err(err) => return Ok(Some(classify_edge_failure(&err))),
        };
        update_page_watermarks(&page, tallies);
        if page.not_modified {
            break;
        }
        if let Some(failure) = items::process_page_items(exec, target, &page.items, tallies).await?
        {
            return Ok(Some(failure));
        }
        if (is_initial_backfill && tallies.carried_over > 0) || !page.has_more {
            break;
        }
        if let Some(failure) = advance_page_cursor(
            page.next_cursor,
            &mut cursor,
            &mut seen,
            page_idx + 1 == max_pages,
            tallies,
        ) {
            return Ok(Some(failure));
        }
    }
    Ok(None)
}

fn advance_page_cursor(
    next_cursor: Option<String>,
    cursor: &mut checklist_integration_core::LinkCursorState,
    seen: &mut std::collections::BTreeSet<String>,
    is_last_page: bool,
    tallies: &mut LinkTallies,
) -> Option<ClassifiedFailure> {
    let Some(next) = continuation(next_cursor, seen) else {
        return Some(classify_edge_failure(
            &checklist_integration_edge::EdgeClientError::InvalidResponse,
        ));
    };
    cursor.opaque_cursor = Some(next);
    cursor.etag = None;
    // Never step over items deferred by the intake limit.
    if is_last_page && tallies.carried_over == 0 {
        tallies.resume = cursor.opaque_cursor.take();
        tallies.carried_over = 1;
    }
    None
}

fn continuation(
    next: Option<String>,
    seen: &mut std::collections::BTreeSet<String>,
) -> Option<String> {
    next.filter(|cursor| !cursor.trim().is_empty() && seen.insert(cursor.clone()))
}

pub(crate) async fn finalize_link_success(
    exec: &LinkExecState<'_>,
    link: &IntegrationLinkRecord,
    tallies: &LinkTallies,
) -> Result<(), RunnerError> {
    exec.runner
        .wait_for_write_admission(exec.run_id, exec.project_id, exec.links_total)
        .await?;
    let next_cursor = compute_next_cursor(&link.cursor_state, tallies);
    let summary_json = json!({
        "run_id": exec.run_id,
        "new": tallies.new,
        "skipped": tallies.skipped,
        "carried_over": tallies.carried_over,
        "failed": 0_u64,
        "page_limit_reached": tallies.resume.is_some(),
    });
    exec.runner
        .store()
        .update_link_cursor(&link.id, &next_cursor, Some(&summary_json), true)
        .await?;
    if link.health_state != LinkHealthState::Healthy || link.last_error_code.is_some() {
        exec.runner
            .store()
            .set_link_health(&link.id, LinkHealthState::Healthy, None)
            .await?;
    }
    Ok(())
}

fn compute_next_cursor(prev: &LinkCursorState, tallies: &LinkTallies) -> LinkCursorState {
    if tallies.carried_over > 0 {
        return LinkCursorState {
            since_timestamp: prev.since_timestamp,
            opaque_cursor: tallies
                .resume
                .clone()
                .or_else(|| prev.opaque_cursor.clone()),
            etag: None,
        };
    }
    LinkCursorState {
        since_timestamp: max_timestamp(prev.since_timestamp, tallies.high_water),
        opaque_cursor: None,
        etag: if prev.opaque_cursor.is_some() {
            None
        } else {
            tallies.latest_etag.clone()
        },
    }
}

fn update_page_watermarks(page: &ChangedItemsPage, tallies: &mut LinkTallies) {
    if let Some(etag) = &page.etag
        && tallies.latest_etag.is_none()
    {
        tallies.latest_etag = Some(etag.clone());
    }
    tallies.high_water = max_timestamp(tallies.high_water, page.high_water_updated_at);
    for item in &page.items {
        tallies.high_water = max_timestamp(tallies.high_water, Some(item.updated_at));
    }
}

fn max_timestamp(a: Option<OffsetDateTime>, b: Option<OffsetDateTime>) -> Option<OffsetDateTime> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.max(y)),
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    }
}

fn build_list_request(
    exec: &LinkExecState<'_>,
    target: &LinkTarget<'_>,
    cursor: &LinkCursorState,
    page_idx: usize,
) -> EdgeExecuteRequest {
    let mut filters = target.link.filters.clone();
    if cursor.since_timestamp.is_some() {
        filters.include_closed = true;
    }
    EdgeExecuteRequest {
        correlation_id: format!("run-{}-link-{}-p{page_idx}", exec.run_id, target.link.id),
        provider_id: target.link.provider_id.clone(),
        scope_key: Some(target.link.external_scope.clone()),
        credential: target.credential.clone(),
        operation: EdgeOperation::ListChangedItems {
            scope: target.scope.clone(),
            cursor: cursor.clone(),
            filters,
            limit: exec.runner.config().page_limit,
        },
    }
}

fn extract_changed_page(result: EdgeOperationResult) -> Result<ChangedItemsPage, RunnerError> {
    match result {
        EdgeOperationResult::ListChangedItems(page) => Ok(page),
        _ => Err(RunnerError::Aborted(
            "edge returned unexpected response for list_changed_items".into(),
        )),
    }
}

pub(crate) fn link_result(
    link: &IntegrationLinkRecord,
    tallies: &LinkTallies,
    reason: Option<IntegrationReasonCode>,
) -> CheckRunLinkResult {
    CheckRunLinkResult {
        link_id: link.id.clone(),
        project_id: link.project_id.clone(),
        provider_id: link.provider_id.clone(),
        external_scope: link.external_scope.clone(),
        new: tallies.new,
        skipped: tallies.skipped,
        carried_over: tallies.carried_over,
        failed: u64::from(reason.is_some()),
        error_code: reason,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_fresh_continuations_can_advance_a_partial_scan() {
        let mut seen = std::collections::BTreeSet::new();
        for missing in [None, Some(" ".into())] {
            assert!(super::continuation(missing, &mut seen).is_none());
        }
        for index in 1..=100 {
            assert!(super::continuation(Some(index.to_string()), &mut seen).is_some());
        }
        assert!(super::continuation(Some("1".into()), &mut seen).is_none());
    }
}
