//! PostgreSQL transactions, installation identity and migration ledger.

mod error;
mod fence;
mod installation;
pub mod postgres;

pub use error::{AuthError, Error, SqlState};
pub use fence::{
    PoolBeginMetrics, begin_exclusive, begin_shared, lock_project_work, lock_record_order,
};
pub use installation::{
    Identity, InitialMode, Installation, Lane, check_identity, initialize, migrate,
};

mod primary;

pub use primary::Primary;

pub mod cache;

mod cutover_marks;

pub use cutover_marks::{mark_external, mark_semantic};
