//! Provider-neutral external issue write-back (`docs/external-integrations.md` §6.1–§6.2, `CL-749`).
//!
//! Owns:
//! - Public-safe `external_note` validation and outbound comment assembly (§6.2).
//! - Transactional outbox planning & enqueueing inside ticket status transitions (§6.1).
//! - Durable outbox delivery worker calling `checklist-integration-edge` outside DB transactions.
//! - Ticket `ExternalItemRef` and `ExternalActionReceiptView` projection for `task_context` and cards.

pub mod config;
pub mod error;
pub mod hooks;
pub mod note;
pub mod planner;
pub mod projection;
mod runtime_hooks;
pub mod worker;

pub use runtime_hooks::{RUNTIME_HOOKS, RuntimeHooks};

pub use config::{CommentStyle, WriteBackConfig};
pub use error::WritebackError;
pub use hooks::{
    StatusTransitionEvent, enqueue_done_for_manifest, enqueue_for_status_transitions,
    extract_commit_sha, parse_external_note_arg, review_context_external_cards,
};
pub use note::{
    ExternalNoteError, build_outbound_comment, fixed_fallback_comment, validate_external_note,
    validate_optional_external_note,
};
pub use planner::{
    DEFAULT_MAX_ATTEMPTS, PlannedItemAction, TicketTransitionTarget, WritebackEnqueueOutcome,
    WritebackTransitionInput, derive_idempotency_marker, enqueue_writeback_for_transition,
    plan_action_for_item,
};
pub use projection::{
    ExternalActionReceiptView, ExternalItemCardView, build_planned_actions,
    load_ticket_external_cards, project_action_receipt, project_external_item_cards,
    project_last_receipt,
};
pub use worker::{
    EdgeActionExecutor, EdgeActionRequest, EdgeBridgeExecutor, ExecutorFuture,
    WritebackDrainSummary, WritebackOutboxWorker, WritebackWorkerConfig,
};
