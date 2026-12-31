//! Retention queries and effects that run inside the caller's transaction.
mod archive;
mod fences;
mod lifecycle;
mod preview_payloads;
pub mod purge_scan;
mod receipt_scan;
pub mod record_proofs;

pub use archive::{
    cancel_archive_job, cancel_for_unarchive, cleanup_job_ids, cleanup_job_json, lock_cleanup_job,
    retry_cleanup_job,
};
pub use fences::{advance_removal, lock_corpus, lock_project_removal, lock_removal};
pub use lifecycle::{
    DueTicket, archive_target_change, closed_policy, due_ticket, due_ticket_page,
    purge_lookahead_ids, retirement_conflicts, save_closed_policy, ticket_status_changed,
};
pub use preview_payloads::{discard_unowned, remove_previews, retire_exclusive_previews};
pub use receipt_scan::ReceiptScan;

mod target;

pub use target::CleanupTarget;

mod pointers;
pub use pointers::{EdgeBudget, TicketPointers};
