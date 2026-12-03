//! Owner and machine refusals for T3 actions disabled in this release.

mod binding;
mod host;

pub use binding::{ApprovedBinding, Binding, approve_binding, revoke_binding, ticket_hint};
pub use host::{
    HostObservation, HostOutcome, LeaseAddress, LeaseRequest, Reason, host_outcome, lease_output,
    validate_lease,
};

use checklist_domain::identity::identifier_valid;
use checklist_store_projects::ReadError;
use serde_json::json;
pub const METHOD: &str = "t3_thread_start";
const START_UNAVAILABLE: &str = "T3_START_UNAVAILABLE";
pub fn start_unavailable() -> ReadError {
    ReadError::Rule(START_UNAVAILABLE, json!({}))
}
fn option_value(id: &str) -> bool {
    identifier_valid(id) && id == id.trim() && !id.starts_with('-')
}

fn path_segment(id: &str) -> bool {
    (1..=200).contains(&id.len())
        && !matches!(id, "." | "..")
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}
