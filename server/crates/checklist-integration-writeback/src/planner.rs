//! Transactional write-back outbox planner and enqueuer (`CL-749`, §6.1).

mod missed;
pub use missed::MissedDone;
mod persist;
mod rules;

use checklist_integration_core::{ExternalActionKind, IntegrationProviderRegistry};
use checklist_store_integrations::{
    ActionTriggerEvent, ExternalItemDisposition, ExternalItemRecord, IntegrationActionRecord,
    LinkState, get_link, list_ticket_external_items,
};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::config::WriteBackConfig;
use crate::error::WritebackError;
use crate::note::validate_optional_external_note;
use persist::{ActionTarget, apply_planned_item, record_disabled_provider_skip};
pub use rules::plan_action_for_item;
pub(crate) use rules::{cancel_action, done_action};

/// Default retry ceiling for outbox delivery attempts (§6.1).
pub const DEFAULT_MAX_ATTEMPTS: i32 = 10;

const MARKER_DOMAIN: &[u8] = b"checklist:writeback:v1";

/// Target status reached by a Checklist ticket transition (§6.1).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TicketTransitionTarget {
    /// Ticket moved to Review via `work_submit`; NEVER enqueues external actions.
    Review,
    /// Ticket transitioned to Done; `review_passed` MUST be `true` to enqueue write-back.
    Done { review_passed: bool },
    /// Ticket was explicitly canceled.
    Canceled,
    /// Ticket was explicitly reopened from Done or Canceled.
    Reopened,
}

/// Inputs for transactional write-back planning inside a ticket status transition (§6.1).
#[derive(Clone, Debug)]
pub struct WritebackTransitionInput<'a> {
    pub store_incarnation: Uuid,
    pub project_id: &'a str,
    pub task_id: &'a str,
    pub transition_revision: i64,
    pub target: TicketTransitionTarget,
    pub external_note: Option<&'a str>,
    pub commit_sha: Option<&'a str>,
}

/// Outcome returned after planning and enqueueing write-back rows inside the transition transaction.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct WritebackEnqueueOutcome {
    pub enqueued: Vec<IntegrationActionRecord>,
    pub skipped_receipts: Vec<IntegrationActionRecord>,
    pub skipped_by_config: usize,
}

/// Pure planned decision for one linked external item during a ticket transition.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PlannedItemAction {
    Enqueue {
        action_kind: ExternalActionKind,
        comment_body: String,
        commit_sha: Option<String>,
    },
    RecordSkipped {
        action_kind: ExternalActionKind,
        comment_body: String,
        reason_text: String,
    },
    SkipNoReceipt,
}

/// Derive a deterministic, opaque 48-char lowercase hex `idempotency_marker` bound to
/// `(store_incarnation, task_id, external_item_id, trigger_event, transition_revision)` (§6.1).
pub fn derive_idempotency_marker(
    store_incarnation: Uuid,
    task_id: &str,
    external_item_id: &str,
    trigger_event: ActionTriggerEvent,
    transition_revision: i64,
) -> String {
    let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
    ctx.update(MARKER_DOMAIN);
    ctx.update(store_incarnation.as_bytes());
    for part in [task_id, external_item_id, trigger_wire(trigger_event)] {
        ctx.update(&(part.len() as u32).to_be_bytes());
        ctx.update(part.as_bytes());
    }
    ctx.update(&transition_revision.to_be_bytes());
    let digest = ctx.finish();
    hex_encode_lower(&digest.as_ref()[..24])
}

/// Enqueue durable outbox actions (or skipped receipts) INSIDE the ticket transition transaction.
///
/// - `Review` (submit) is a strict no-op: changes nothing externally.
/// - `Done { review_passed: false }` is refused with `InvalidTransition`.
/// - `Done { review_passed: true }`, `Canceled`, and `Reopened` commit atomically with `tx`.
pub async fn enqueue_writeback_for_transition(
    db: &mut PgConnection,
    registry: &IntegrationProviderRegistry,
    input: &WritebackTransitionInput<'_>,
) -> Result<WritebackEnqueueOutcome, WritebackError> {
    let Some(trigger) = resolve_trigger(input.target)? else {
        return Ok(WritebackEnqueueOutcome::default());
    };
    let validated_note = validate_optional_external_note(input.external_note)?;
    let items = list_ticket_external_items(db, input.project_id, input.task_id).await?;
    let mut outcome = WritebackEnqueueOutcome::default();
    for item in items {
        process_item(
            db,
            registry,
            input,
            (trigger, validated_note.as_deref()),
            &item,
            &mut outcome,
        )
        .await?;
    }
    Ok(outcome)
}

async fn process_item(
    db: &mut PgConnection,
    registry: &IntegrationProviderRegistry,
    input: &WritebackTransitionInput<'_>,
    context: (ActionTriggerEvent, Option<&str>),
    item: &ExternalItemRecord,
    outcome: &mut WritebackEnqueueOutcome,
) -> Result<(), WritebackError> {
    let (trigger, validated_note) = context;
    if !is_active_item(item) {
        return Ok(());
    }
    let Some(link_id) = item.link_id.as_deref() else {
        return Ok(());
    };
    let link = get_link(db, link_id).await?;
    if link.removed_at.is_some() || link.state == LinkState::NoAccount {
        return Ok(());
    }
    let marker = derive_idempotency_marker(
        input.store_incarnation,
        input.task_id,
        &item.id,
        trigger,
        input.transition_revision,
    );
    let target = ActionTarget {
        link_id: &link.id,
        connection_id: &link.connection_id,
        external_item_id: &item.id,
        marker: &marker,
    };
    // A historical link can outlive its compiled provider. Never make that block
    // the local ticket transition or grant a write based on stored metadata.
    let Ok(manifest) = registry.require_enabled(&link.provider_id) else {
        let skipped = record_disabled_provider_skip(db, input, &target, trigger).await?;
        outcome.skipped_receipts.push(skipped);
        return Ok(());
    };
    let config = WriteBackConfig::from_link_value(&link.write_back_config);
    let mut checked_input = input.clone();
    checked_input.external_note = validated_note;
    let planned = plan_action_for_item(manifest, &config, item, trigger, &checked_input)?;
    apply_planned_item(db, &target, (trigger, input, planned), outcome).await
}

fn resolve_trigger(
    target: TicketTransitionTarget,
) -> Result<Option<ActionTriggerEvent>, WritebackError> {
    match target {
        TicketTransitionTarget::Review => Ok(None),
        TicketTransitionTarget::Done {
            review_passed: false,
        } => Err(WritebackError::InvalidTransition(
            "Done write-back requires all required review gates to pass",
        )),
        TicketTransitionTarget::Done {
            review_passed: true,
        } => Ok(Some(ActionTriggerEvent::Done)),
        TicketTransitionTarget::Canceled => Ok(Some(ActionTriggerEvent::Cancel)),
        TicketTransitionTarget::Reopened => Ok(Some(ActionTriggerEvent::Reopen)),
    }
}

const fn is_active_item(item: &ExternalItemRecord) -> bool {
    matches!(
        item.disposition,
        ExternalItemDisposition::Imported | ExternalItemDisposition::Linked
    )
}

pub(crate) const fn trigger_wire(trigger: ActionTriggerEvent) -> &'static str {
    match trigger {
        ActionTriggerEvent::Done => "done",
        ActionTriggerEvent::Cancel => "cancel",
        ActionTriggerEvent::Reopen => "reopen",
    }
}

pub(crate) const fn action_kind_wire(kind: ExternalActionKind) -> &'static str {
    match kind {
        ExternalActionKind::Comment => "comment",
        ExternalActionKind::CloseCompleted => "close_completed",
        ExternalActionKind::CloseNotPlanned => "close_not_planned",
        ExternalActionKind::Reopen => "reopen",
        ExternalActionKind::Resolve => "resolve",
        ExternalActionKind::Unresolve => "unresolve",
    }
}

fn hex_encode_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}
