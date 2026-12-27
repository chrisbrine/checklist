//! Sequential single-link check execution (`docs/external-integrations.md` §3.3, §4.4–§4.5).
//!
//! Strictly holds zero database connections or locks during outbound edge HTTP calls:
//! reads link/connection state in a short query, calls `checklist-integration-edge`,
//! then opens short writes for item handoff and cursor advancement.

mod classify;
mod items;

use checklist_integration_core::{
    ChangedItemsPage, ExternalScope, IntegrationReasonCode, LinkCursorState,
};
use checklist_integration_edge::{
    EdgeCredentialInput, EdgeExecuteRequest, EdgeOperation, EdgeOperationResult,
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
}

/// Execute one active link end-to-end with fault isolation and zero DB locks during I/O.
pub(crate) async fn execute_single_link(
    exec: &LinkExecState<'_>,
    link: &IntegrationLinkRecord,
) -> Result<CheckRunLinkResult, RunnerError> {
    exec.runner
        .wait_for_write_admission(exec.run_id, exec.project_id, exec.links_total)
        .await?;
    let credential = match load_link_credential(exec, link).await? {
        Ok(cred) => cred,
        Err(reason) => return Ok(failed_link_result(link, reason)),
    };
    let target = LinkTarget {
        link,
        scope: link_to_scope(link),
        credential,
    };
    let mut tallies = LinkTallies {
        high_water: link.cursor_state.since_timestamp,
        latest_etag: link.cursor_state.etag.clone(),
        ..LinkTallies::default()
    };
    if let Some(failure) = run_link_pages(exec, &target, &mut tallies).await? {
        exec.runner
            .wait_for_write_admission(exec.run_id, exec.project_id, exec.links_total)
            .await?;
        apply_link_failure_health(exec.runner.store(), link, &failure).await;
        return Ok(failed_link_result(link, failure.reason_code));
    }
    finalize_link_success(exec, link, &tallies).await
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
    let mut cursor = LinkCursorState {
        since_timestamp: target.link.cursor_state.since_timestamp,
        opaque_cursor: None,
        etag: target.link.cursor_state.etag.clone(),
    };
    for page_idx in 0..exec.runner.config().max_pages_per_link {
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
        if !page.has_more || page.next_cursor.is_none() {
            break;
        }
        cursor.opaque_cursor = page.next_cursor;
        cursor.etag = None;
    }
    Ok(None)
}

async fn finalize_link_success(
    exec: &LinkExecState<'_>,
    link: &IntegrationLinkRecord,
    tallies: &LinkTallies,
) -> Result<CheckRunLinkResult, RunnerError> {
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
    Ok(CheckRunLinkResult {
        link_id: link.id.clone(),
        project_id: link.project_id.clone(),
        provider_id: link.provider_id.clone(),
        external_scope: link.external_scope.clone(),
        new: tallies.new,
        skipped: tallies.skipped,
        carried_over: tallies.carried_over,
        failed: 0,
        error_code: None,
    })
}

fn compute_next_cursor(prev: &LinkCursorState, tallies: &LinkTallies) -> LinkCursorState {
    if tallies.carried_over > 0 {
        return LinkCursorState {
            since_timestamp: prev.since_timestamp,
            opaque_cursor: None,
            etag: None,
        };
    }
    LinkCursorState {
        since_timestamp: max_timestamp(prev.since_timestamp, tallies.high_water),
        opaque_cursor: None,
        etag: tallies.latest_etag.clone().or_else(|| prev.etag.clone()),
    }
}

fn update_page_watermarks(page: &ChangedItemsPage, tallies: &mut LinkTallies) {
    if let Some(etag) = &page.etag {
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

fn failed_link_result(
    link: &IntegrationLinkRecord,
    reason_code: IntegrationReasonCode,
) -> CheckRunLinkResult {
    CheckRunLinkResult {
        link_id: link.id.clone(),
        project_id: link.project_id.clone(),
        provider_id: link.provider_id.clone(),
        external_scope: link.external_scope.clone(),
        new: 0,
        skipped: 0,
        carried_over: 0,
        failed: 1,
        error_code: Some(reason_code),
    }
}
