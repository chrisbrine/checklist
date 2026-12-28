//! Per-item edge full-item fetch, skip persistence, and handoff to `LinkItemProcessor`.

use checklist_integration_core::{
    ExternalItem, ExternalItemSummary, IntegrationReasonCode, NormalizedExternalState,
};
use checklist_integration_edge::{
    EdgeClientError, EdgeExecuteRequest, EdgeOperation, EdgeOperationResult,
};
use checklist_store_integrations::{
    ExternalItemDisposition, ExternalItemRecord, IntegrationLinkRecord, RecordSkippedItemInput,
    UpdateItemObservationInput,
};
use time::OffsetDateTime;

use crate::error::RunnerError;
use crate::health::{ClassifiedFailure, classify_edge_failure};
use crate::link_exec::classify::{
    SummaryDecision, classify_summary, summary_digest, summary_identity,
};
use crate::link_exec::{LinkExecState, LinkTallies, LinkTarget};
use crate::processor::{ItemProcessOutcome, RetrievedItemHandoff};

struct FetchPlan<'a> {
    summary: &'a ExternalItemSummary,
    existing: Option<ExternalItemRecord>,
    is_new_candidate: bool,
}

pub(super) async fn process_page_items(
    exec: &LinkExecState<'_>,
    target: &LinkTarget<'_>,
    items: &[ExternalItemSummary],
    tallies: &mut LinkTallies,
) -> Result<Option<ClassifiedFailure>, RunnerError> {
    for summary in items {
        if let Some(failure) = process_one_summary(exec, target, summary, tallies).await? {
            return Ok(Some(failure));
        }
    }
    Ok(None)
}

async fn process_one_summary(
    exec: &LinkExecState<'_>,
    target: &LinkTarget<'_>,
    summary: &ExternalItemSummary,
    tallies: &mut LinkTallies,
) -> Result<Option<ClassifiedFailure>, RunnerError> {
    exec.runner
        .wait_for_write_admission(exec.run_id, exec.project_id, exec.links_total)
        .await?;
    let existing = exec
        .runner
        .store()
        .lookup_latest_external_item(
            &target.link.provider_id,
            &target.link.host,
            &target.link.external_scope,
            &summary.external_id,
        )
        .await?;
    match classify_summary(target.link, summary, existing, tallies.new) {
        SummaryDecision::SkipDeduplicated => tallies.skipped += 1,
        SummaryDecision::CarryOver => tallies.carried_over += 1,
        SummaryDecision::RecordSkipped(disposition) => {
            record_skipped_summary(exec, target.link, summary, disposition).await?;
            tallies.skipped += 1;
        }
        SummaryDecision::FetchForProcessor {
            is_new_candidate,
            existing,
        } => {
            let plan = FetchPlan {
                summary,
                existing: existing.map(|rec| *rec),
                is_new_candidate,
            };
            return fetch_and_handoff(exec, target, plan, tallies).await;
        }
    }
    Ok(None)
}

async fn fetch_and_handoff(
    exec: &LinkExecState<'_>,
    target: &LinkTarget<'_>,
    plan: FetchPlan<'_>,
    tallies: &mut LinkTallies,
) -> Result<Option<ClassifiedFailure>, RunnerError> {
    let req = EdgeExecuteRequest {
        correlation_id: format!("run-{}-item-{}", exec.run_id, plan.summary.external_id),
        provider_id: target.link.provider_id.clone(),
        scope_key: Some(target.link.external_scope.clone()),
        credential: target.credential.clone(),
        operation: EdgeOperation::FetchItemFull {
            scope: target.scope.clone(),
            external_id: plan.summary.external_id.clone(),
        },
    };
    let item = match exec.runner.edge().execute(&req).await {
        Ok(resp) => extract_full_item(resp.result)?,
        Err(err) => return handle_fetch_error(exec, plan.existing.as_ref(), err, tallies).await,
    };
    exec.runner
        .wait_for_write_admission(exec.run_id, exec.project_id, exec.links_total)
        .await?;
    // An issue may close between the list and detail requests. Keep live
    // records intact so existing ticket activity can still observe closures.
    if plan.is_new_candidate && item.normalized_state != NormalizedExternalState::Open {
        if plan.existing.is_none() {
            let closed = ExternalItemSummary {
                normalized_state: item.normalized_state,
                state_label: item.state_label,
                updated_at: item.updated_at,
                ..plan.summary.clone()
            };
            record_skipped_summary(
                exec,
                target.link,
                &closed,
                ExternalItemDisposition::SkippedClosed,
            )
            .await?;
        }
        tallies.skipped += 1;
        return Ok(None);
    }
    let outcome = exec
        .runner
        .processor()
        .handle_item(RetrievedItemHandoff {
            run_id: exec.run_id.to_owned(),
            link: target.link.clone(),
            item,
            existing: plan.existing,
            is_new_candidate: plan.is_new_candidate,
        })
        .await?;
    apply_outcome(outcome, tallies);
    Ok(None)
}

async fn handle_fetch_error(
    exec: &LinkExecState<'_>,
    existing: Option<&ExternalItemRecord>,
    err: EdgeClientError,
    tallies: &mut LinkTallies,
) -> Result<Option<ClassifiedFailure>, RunnerError> {
    let failure = classify_edge_failure(&err);
    if failure.reason_code != IntegrationReasonCode::ItemDeletedOrTransferred {
        return Ok(Some(failure));
    }
    if let Some(record) = existing {
        exec.runner
            .wait_for_write_admission(exec.run_id, exec.project_id, exec.links_total)
            .await?;
        let _ = exec
            .runner
            .store()
            .update_item_observation(&UpdateItemObservationInput {
                id: record.id.clone(),
                normalized_state: NormalizedExternalState::Unknown,
                state_label: NormalizedExternalState::Unknown.default_label().to_owned(),
                visibility: record.visibility,
                counts: record.counts.clone(),
                last_external_updated_at: record.last_external_updated_at,
                observed_at: OffsetDateTime::now_utc(),
                content_sha256: record.content_sha256,
                latest_activity_summary: None,
                last_error_code: Some(IntegrationReasonCode::ItemDeletedOrTransferred),
            })
            .await?;
    }
    tallies.skipped += 1;
    Ok(None)
}

fn apply_outcome(outcome: ItemProcessOutcome, tallies: &mut LinkTallies) {
    match outcome {
        ItemProcessOutcome::New => tallies.new += 1,
        ItemProcessOutcome::Skipped => tallies.skipped += 1,
        ItemProcessOutcome::CarriedOver => tallies.carried_over += 1,
    }
}

async fn record_skipped_summary(
    exec: &LinkExecState<'_>,
    link: &IntegrationLinkRecord,
    summary: &ExternalItemSummary,
    disposition: ExternalItemDisposition,
) -> Result<(), RunnerError> {
    let observed_at = OffsetDateTime::now_utc();
    let content_sha256 = summary_digest(link, summary);
    let identity = summary_identity(link, summary);
    let skipped_input = RecordSkippedItemInput {
        disposition,
        observed_at,
        content_sha256,
        identity,
        visibility: link.visibility,
        counts: None,
        link_id: Some(link.id.clone()),
        project_id: link.project_id.clone(),
        normalized_state: summary.normalized_state,
        state_label: summary.state_label.clone(),
        last_external_updated_at: Some(summary.updated_at),
        url: summary.url.clone(),
        short_ref: summary.short_ref.clone(),
        external_key: summary.external_key.clone(),
    };
    exec.runner
        .store()
        .record_skipped_item(&skipped_input)
        .await?;
    Ok(())
}

fn extract_full_item(result: EdgeOperationResult) -> Result<ExternalItem, RunnerError> {
    match result {
        EdgeOperationResult::FetchItemFull(item) => Ok(*item),
        _ => Err(RunnerError::Aborted(
            "edge returned unexpected response for fetch_item_full".into(),
        )),
    }
}
