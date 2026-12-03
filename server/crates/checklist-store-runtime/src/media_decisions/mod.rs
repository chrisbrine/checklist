//! Media decision service composition.

mod service;
mod warning_dispatch;

pub(crate) use checklist_store_media_decisions::reserved_chunk_command;
pub use checklist_store_media_decisions::{
    Fault, METHODS, Method, TerminalMediaNotes, check_deletion_projection, project_deletion_result,
    recheck_round_item, target_candidates, ticket_terminated,
};
pub use service::{DeletionProgress, DeletionRun, MediaDecisions, PreparedDeletion};
