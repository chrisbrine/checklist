//! Admitted retention reads and protected lifecycle/operation execution.
mod lifecycle;
mod queued;
mod reads;
pub use lifecycle::{
    closed_turn, closed_turn_bound, due_tickets, requeue_backup_waiters, retire_cleanup_previews,
};
pub use queued::Queued;
pub use reads::{ReadContext, grant_generation, read};

mod access;
pub use access::{Retention, RetentionError};
