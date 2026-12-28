//! Pure provider-neutral write-back action planning rules (`CL-749`, §6.1–§6.2).

use checklist_integration_core::{
    ExternalActionKind, IntegrationProviderManifest, ProviderCategory,
};
use checklist_store_integrations::{ActionTriggerEvent, ExternalItemRecord};

use crate::config::WriteBackConfig;
use crate::error::WritebackError;
use crate::note::build_outbound_comment;
use crate::planner::{PlannedItemAction, WritebackTransitionInput};

/// Plan the provider-neutral write-back action for a single linked external item (§6.1–§6.2).
pub fn plan_action_for_item(
    manifest: &IntegrationProviderManifest,
    config: &WriteBackConfig,
    item: &ExternalItemRecord,
    trigger: ActionTriggerEvent,
    input: &WritebackTransitionInput<'_>,
) -> Result<PlannedItemAction, WritebackError> {
    match trigger {
        ActionTriggerEvent::Done => plan_done_action(manifest, config, input),
        ActionTriggerEvent::Cancel => plan_cancel_action(manifest, config, input),
        ActionTriggerEvent::Reopen => plan_reopen_action(manifest, config, item, input),
    }
}

fn plan_done_action(
    manifest: &IntegrationProviderManifest,
    config: &WriteBackConfig,
    input: &WritebackTransitionInput<'_>,
) -> Result<PlannedItemAction, WritebackError> {
    let Some(action_kind) = done_action(manifest, config) else {
        return Ok(PlannedItemAction::SkipNoReceipt);
    };
    let comment_body = build_outbound_comment(
        config,
        ActionTriggerEvent::Done,
        action_kind,
        input.external_note,
        input.commit_sha,
    )?;
    let commit_sha = input
        .commit_sha
        .map(str::trim)
        .filter(|sha| !sha.is_empty())
        .map(str::to_owned);
    Ok(PlannedItemAction::Enqueue {
        action_kind,
        comment_body,
        commit_sha,
    })
}

fn plan_cancel_action(
    manifest: &IntegrationProviderManifest,
    config: &WriteBackConfig,
    input: &WritebackTransitionInput<'_>,
) -> Result<PlannedItemAction, WritebackError> {
    let Some(action_kind) = cancel_action(manifest, config) else {
        return Ok(PlannedItemAction::SkipNoReceipt);
    };
    let comment_body = build_outbound_comment(
        config,
        ActionTriggerEvent::Cancel,
        action_kind,
        input.external_note,
        None,
    )?;
    Ok(PlannedItemAction::Enqueue {
        action_kind,
        comment_body,
        commit_sha: None,
    })
}

fn plan_reopen_action(
    manifest: &IntegrationProviderManifest,
    config: &WriteBackConfig,
    item: &ExternalItemRecord,
    input: &WritebackTransitionInput<'_>,
) -> Result<PlannedItemAction, WritebackError> {
    let caps = manifest.capabilities;
    let action_kind = if item.checklist_resolved_at.is_some()
        || (manifest.category == ProviderCategory::ErrorMonitor && caps.unresolve)
        || (!caps.reopen && caps.unresolve)
    {
        ExternalActionKind::Unresolve
    } else if caps.reopen {
        ExternalActionKind::Reopen
    } else {
        ExternalActionKind::Comment
    };
    if item.checklist_closed_by_action_id.is_none() {
        return Ok(PlannedItemAction::RecordSkipped {
            action_kind,
            comment_body: "Reopened.".to_owned(),
            reason_text: "Skipped reopen: Checklist did not close or resolve this external item."
                .to_owned(),
        });
    }
    if !manifest.enabled || !config.allows_reopen() || !caps.supports_action(action_kind) {
        return Ok(PlannedItemAction::SkipNoReceipt);
    }
    let comment_body = build_outbound_comment(
        config,
        ActionTriggerEvent::Reopen,
        action_kind,
        input.external_note,
        None,
    )?;
    Ok(PlannedItemAction::Enqueue {
        action_kind,
        comment_body,
        commit_sha: None,
    })
}

/// Keep projected actions and the outbox on the same manifest and link policy.
pub(crate) fn done_action(
    manifest: &IntegrationProviderManifest,
    config: &WriteBackConfig,
) -> Option<ExternalActionKind> {
    let caps = manifest.capabilities;
    if !manifest.enabled || !config.close_on_done {
        None
    } else if caps.resolve && (manifest.category == ProviderCategory::ErrorMonitor || !caps.close) {
        Some(ExternalActionKind::Resolve)
    } else if caps.close {
        Some(ExternalActionKind::CloseCompleted)
    } else {
        caps.comment.then_some(ExternalActionKind::Comment)
    }
}

pub(crate) fn cancel_action(
    manifest: &IntegrationProviderManifest,
    config: &WriteBackConfig,
) -> Option<ExternalActionKind> {
    let caps = manifest.capabilities;
    if !manifest.enabled {
        None
    } else if config.close_on_cancel && caps.close_not_planned {
        Some(ExternalActionKind::CloseNotPlanned)
    } else if config.close_on_cancel && caps.close {
        Some(ExternalActionKind::CloseCompleted)
    } else {
        (config.comment_on_cancel && caps.comment).then_some(ExternalActionKind::Comment)
    }
}
