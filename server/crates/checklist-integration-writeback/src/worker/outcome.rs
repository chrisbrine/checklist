//! Receipt persistence, item observation sync, retry backoff and health updates (§2.1, §6.1).

use checklist_integration_core::{
    ActionAppliedVia, ActionReceiptState, ExternalActionKind, ExternalActionReceipt,
    IntegrationProviderRegistry, IntegrationReasonCode, NormalizedExternalState,
};
use checklist_integration_edge::{
    EdgeClientError,
    metrics::{IntegrationWorkKind, IntegrationWorkOutcome, record_integration_work},
};
use checklist_store_integrations::{
    ActionOutboxState, ConnectionState, ExternalItemRecord, IntegrationActionRecord,
    IntegrationStore, LinkHealthState, UpdateItemObservationInput,
};
use time::OffsetDateTime;

use crate::error::WritebackError;
use crate::worker::WritebackDrainSummary;
use crate::worker::classify::{ErrorDisposition, classify_edge_error};

pub(super) async fn record_terminal_receipt(
    store: &IntegrationStore,
    lease_owner: &str,
    action: &IntegrationActionRecord,
    receipt: &ExternalActionReceipt,
    summary: &mut WritebackDrainSummary,
) -> Result<(), WritebackError> {
    let _ = store
        .record_action_receipt(&action.id, lease_owner, receipt)
        .await?;
    match receipt.state {
        ActionReceiptState::Applied => summary.applied += 1,
        ActionReceiptState::Skipped => summary.skipped += 1,
        ActionReceiptState::Failed => summary.failed += 1,
        ActionReceiptState::Pending => {}
    }
    Ok(())
}

pub(super) async fn handle_receipt(
    store: &IntegrationStore,
    registry: &IntegrationProviderRegistry,
    lease_owner: &str,
    inputs: (
        &IntegrationActionRecord,
        &ExternalItemRecord,
        &ExternalActionReceipt,
    ),
    summary: &mut WritebackDrainSummary,
) -> Result<(), WritebackError> {
    let (action, item, receipt) = inputs;
    record_terminal_receipt(store, lease_owner, action, receipt, summary).await?;
    let outcome = match receipt.state {
        ActionReceiptState::Applied | ActionReceiptState::Skipped => IntegrationWorkOutcome::Ok,
        ActionReceiptState::Failed | ActionReceiptState::Pending => IntegrationWorkOutcome::Error,
    };
    record_integration_work(
        &item.identity.provider_id,
        IntegrationWorkKind::Writeback,
        outcome,
    );
    if receipt.state == ActionReceiptState::Applied {
        sync_applied_item_state(store, registry, action.action_kind, item, receipt.at).await?;
    } else if receipt.applied_via == Some(ActionAppliedVia::ItemGone)
        || receipt.reason_code == Some(IntegrationReasonCode::ItemDeletedOrTransferred)
    {
        mark_item_gone(store, item, receipt.at).await?;
    }
    Ok(())
}

pub(super) async fn handle_edge_error(
    store: &IntegrationStore,
    lease_owner: &str,
    inputs: (
        &IntegrationActionRecord,
        &ExternalItemRecord,
        &EdgeClientError,
    ),
    summary: &mut WritebackDrainSummary,
) -> Result<(), WritebackError> {
    let (action, item, err) = inputs;
    let now = OffsetDateTime::now_utc();
    let disposition = classify_edge_error(err, now);
    if let ErrorDisposition::Transient {
        reason_code,
        retry_after_secs,
    } = disposition
    {
        let metric_outcome = if reason_code == IntegrationReasonCode::RateLimited {
            IntegrationWorkOutcome::RateLimited429
        } else {
            IntegrationWorkOutcome::Retry
        };
        record_integration_work(
            &item.identity.provider_id,
            IntegrationWorkKind::Writeback,
            metric_outcome,
        );
        return handle_transient_error(
            store,
            lease_owner,
            action,
            (reason_code, retry_after_secs, now),
            summary,
        )
        .await;
    }
    record_integration_work(
        &item.identity.provider_id,
        IntegrationWorkKind::Writeback,
        IntegrationWorkOutcome::Error,
    );
    let receipt = apply_permanent_disposition(store, action, item, disposition, now).await?;
    record_terminal_receipt(store, lease_owner, action, &receipt, summary).await
}

async fn apply_permanent_disposition(
    store: &IntegrationStore,
    action: &IntegrationActionRecord,
    item: &ExternalItemRecord,
    disposition: ErrorDisposition,
    now: OffsetDateTime,
) -> Result<ExternalActionReceipt, WritebackError> {
    match disposition {
        ErrorDisposition::AccountPermanent {
            reason_code,
            missing_permissions,
            message,
        } => {
            let _ = store
                .set_connection_health(
                    &action.connection_id,
                    ConnectionState::NeedsAttention,
                    Some(reason_code),
                    &missing_permissions,
                )
                .await?;
            Ok(failed_receipt(now, Some(reason_code), message))
        }
        ErrorDisposition::LinkPermanent {
            reason_code,
            message,
        } => {
            let _ = store
                .set_link_health(
                    &action.link_id,
                    LinkHealthState::NeedsAttention,
                    Some(reason_code),
                )
                .await?;
            Ok(failed_receipt(now, Some(reason_code), message))
        }
        ErrorDisposition::ItemGone { message } => {
            mark_item_gone(store, item, now).await?;
            Ok(item_gone_receipt(now, message))
        }
        ErrorDisposition::Permanent {
            reason_code,
            message,
        } => Ok(failed_receipt(now, reason_code, message)),
        ErrorDisposition::Transient { reason_code, .. } => Ok(failed_receipt(
            now,
            Some(reason_code),
            "transient error".to_owned(),
        )),
    }
}

async fn handle_transient_error(
    store: &IntegrationStore,
    lease_owner: &str,
    action: &IntegrationActionRecord,
    info: (IntegrationReasonCode, Option<i64>, OffsetDateTime),
    summary: &mut WritebackDrainSummary,
) -> Result<(), WritebackError> {
    let (reason_code, retry_after_secs, now) = info;
    if action.attempts >= action.max_attempts {
        let text = format!(
            "External update failed after {} attempts ({reason_code}).",
            action.attempts
        );
        let receipt = failed_receipt(now, Some(reason_code), text);
        return record_terminal_receipt(store, lease_owner, action, &receipt, summary).await;
    }
    let updated = store
        .record_action_retry(&action.id, lease_owner, reason_code, retry_after_secs)
        .await?;
    match updated.state {
        ActionOutboxState::Pending => summary.retried += 1,
        ActionOutboxState::Failed => summary.failed += 1,
        ActionOutboxState::CanceledDisconnect => summary.skipped += 1,
        _ => {}
    }
    Ok(())
}

async fn sync_applied_item_state(
    store: &IntegrationStore,
    registry: &IntegrationProviderRegistry,
    kind: ExternalActionKind,
    item: &ExternalItemRecord,
    at: OffsetDateTime,
) -> Result<(), WritebackError> {
    let next_state = match kind {
        ExternalActionKind::Comment => return Ok(()),
        ExternalActionKind::CloseCompleted | ExternalActionKind::CloseNotPlanned => {
            NormalizedExternalState::Closed
        }
        ExternalActionKind::Resolve => NormalizedExternalState::Resolved,
        ExternalActionKind::Reopen | ExternalActionKind::Unresolve => NormalizedExternalState::Open,
    };
    let state_label = registry
        .manifest(&item.identity.provider_id)
        .map(|m| m.state_label(next_state).to_owned())
        .unwrap_or_else(|_| next_state.default_label().to_owned());
    let _ = store
        .update_item_observation(&UpdateItemObservationInput {
            id: item.id.clone(),
            normalized_state: next_state,
            state_label,
            visibility: item.visibility,
            counts: item.counts.clone(),
            last_external_updated_at: Some(at),
            observed_at: at,
            content_sha256: item.content_sha256,
            latest_activity_summary: None,
            last_error_code: None,
        })
        .await?;
    Ok(())
}

async fn mark_item_gone(
    store: &IntegrationStore,
    item: &ExternalItemRecord,
    at: OffsetDateTime,
) -> Result<(), WritebackError> {
    let _ = store
        .update_item_observation(&UpdateItemObservationInput {
            id: item.id.clone(),
            normalized_state: NormalizedExternalState::Unknown,
            state_label: NormalizedExternalState::Unknown.default_label().to_owned(),
            visibility: item.visibility,
            counts: item.counts.clone(),
            last_external_updated_at: item.last_external_updated_at,
            observed_at: at,
            content_sha256: item.content_sha256,
            latest_activity_summary: None,
            last_error_code: Some(IntegrationReasonCode::ItemDeletedOrTransferred),
        })
        .await?;
    Ok(())
}

fn item_gone_receipt(at: OffsetDateTime, message: String) -> ExternalActionReceipt {
    ExternalActionReceipt {
        state: ActionReceiptState::Skipped,
        applied_via: Some(ActionAppliedVia::ItemGone),
        text: message,
        at,
        external_action_id: None,
        reason_code: Some(IntegrationReasonCode::ItemDeletedOrTransferred),
    }
}

fn failed_receipt(
    at: OffsetDateTime,
    reason_code: Option<IntegrationReasonCode>,
    message: String,
) -> ExternalActionReceipt {
    ExternalActionReceipt {
        state: ActionReceiptState::Failed,
        applied_via: None,
        text: message,
        at,
        external_action_id: None,
        reason_code,
    }
}
