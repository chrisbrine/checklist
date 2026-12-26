//! Outbox receipt view formatting (`CL-749`, §1.5, §6.1).

use checklist_integration_core::{
    ActionAppliedVia, ActionReceiptState, ExternalActionKind, ExternalItemLastReceipt,
    IntegrationReasonCode,
};
use checklist_store_integrations::{
    ActionOutboxState, ActionTriggerEvent, IntegrationActionRecord,
};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

/// Formatted outbox receipt view for ticket detail cards and `task_context` (§1.5, §6.1).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ExternalActionReceiptView {
    pub action_id: String,
    pub external_item_id: String,
    pub trigger_event: ActionTriggerEvent,
    pub action_kind: ExternalActionKind,
    pub state: ActionReceiptState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied_via: Option<ActionAppliedVia>,
    pub text: String,
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
    pub attempts: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_action_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason_code: Option<IntegrationReasonCode>,
}

/// Format one outbox row as a ticket-facing `ExternalActionReceiptView`.
pub fn project_action_receipt(action: &IntegrationActionRecord) -> ExternalActionReceiptView {
    let (state, applied_via, text, at, external_action_id, reason_code) = match &action.receipt {
        Some(receipt) => (
            receipt.state,
            receipt.applied_via,
            receipt.text.clone(),
            receipt.at,
            receipt.external_action_id.clone(),
            receipt.reason_code.or(action.last_error_code),
        ),
        None => (
            outbox_to_receipt_state(action.state),
            None,
            synthesize_receipt_text(action),
            action.completed_at.unwrap_or(action.updated_at),
            None,
            action.last_error_code,
        ),
    };
    ExternalActionReceiptView {
        action_id: action.id.clone(),
        external_item_id: action.external_item_id.clone(),
        trigger_event: action.trigger_event,
        action_kind: action.action_kind,
        state,
        applied_via,
        text,
        at,
        attempts: action.attempts,
        external_action_id,
        reason_code,
    }
}

/// Project one outbox row into `ExternalItemRef.last_receipt` (§1.5).
pub fn project_last_receipt(action: &IntegrationActionRecord) -> ExternalItemLastReceipt {
    let view = project_action_receipt(action);
    ExternalItemLastReceipt {
        state: view.state,
        text: view.text,
        at: view.at,
        reason_code: view.reason_code,
    }
}

const fn outbox_to_receipt_state(state: ActionOutboxState) -> ActionReceiptState {
    match state {
        ActionOutboxState::Pending | ActionOutboxState::Leased => ActionReceiptState::Pending,
        ActionOutboxState::Applied => ActionReceiptState::Applied,
        ActionOutboxState::Skipped | ActionOutboxState::CanceledDisconnect => {
            ActionReceiptState::Skipped
        }
        ActionOutboxState::Failed => ActionReceiptState::Failed,
    }
}

fn synthesize_receipt_text(action: &IntegrationActionRecord) -> String {
    match action.state {
        ActionOutboxState::Pending | ActionOutboxState::Leased => {
            if action.attempts > 0 {
                format!(
                    "Pending retry (attempt {} of {}).",
                    action.attempts, action.max_attempts
                )
            } else {
                "Update queued for external item.".to_owned()
            }
        }
        ActionOutboxState::Applied => "External item updated.".to_owned(),
        ActionOutboxState::Skipped => "External update skipped.".to_owned(),
        ActionOutboxState::CanceledDisconnect => {
            "Canceled because the integration link or account was disconnected.".to_owned()
        }
        ActionOutboxState::Failed => match action.last_error_code {
            Some(code) => format!("External update failed ({code})."),
            None => "External update failed.".to_owned(),
        },
    }
}
