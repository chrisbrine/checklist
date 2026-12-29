//! Admitted retention reads and protected lifecycle/operation execution.
mod lifecycle;
mod queued;
mod reads;
pub use lifecycle::{
    ClosedScan, PURGE_LIMIT, PrecheckedBatch, PreviewCheck, ProjectRetentionProbe,
    PurgeReceiptScan, ReadyPurgeTicket, SharedPreviews, TicketTarget, closed_turn,
    closed_turn_bound, closed_turn_prepared, due_tickets, finish_preview_check,
    narrow_shared_overflow, precheck_purge_batch, prescan_shared_previews, probe_project_retention,
    purge_lookahead_tickets, requeue_backup_waiters, retire_cleanup_previews,
};
pub use queued::Queued;
pub use reads::{ReadContext, grant_generation, read};

mod access;
pub use access::{Retention, RetentionError};
