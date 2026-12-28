//! Interpret source capture command receipts for a session. Live binding checks
//! and local operation state stay with the broker.

mod guidance;
mod read;
mod reconcile;

use checklist_client_transport::mcp::setup_result;
pub use guidance::{
    decorate_uncertain_wait, deferred_unavailable_result, operation_not_found_failure,
    source_failure_reply,
};
pub use read::{applied, read_result, verified};
pub use reconcile::{
    OperationRead, is_wait, parse_operation_call, parse_operation_read, reconcile_missing,
};
