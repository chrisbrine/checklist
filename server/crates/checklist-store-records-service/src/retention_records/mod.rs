//! Admitted retention reads and protected operation execution.
mod queued;
mod reads;
pub use queued::Queued;
pub use reads::{ReadContext, grant_generation, read};

mod access;
pub use access::{Retention, RetentionError};
