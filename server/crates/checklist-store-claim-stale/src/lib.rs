//! Cause-differentiated `STALE_CLAIM` classification and claim closure helpers (CL-839).

mod capture;
mod closure;
mod faults;
mod review;
pub mod review_auth;
pub mod review_claim;
mod stale;

pub use capture::stale_capture_fault;
pub use closure::{
    ChangesSincePriorInput, PriorCheckpoint, attach_final_report, check_closure_action,
    check_expected_revision, checkpoint_event_payload, closure_observation_ref, closure_reply,
    continuation, credential_reply, format_changes_since_prior, parse_credential_args,
    populate_checkpoint_reply, recovery_details_json, unproved,
};
pub use faults::{
    can_resume_returned, claim_conflict_fault, credential_stale_fault, matches_owner_attempt,
    revision_mismatch_fault, stale_no_active_attempt, stale_session_generation,
};
pub use review::{ReviewAttemptRef, active_review_conflict, stale_review_attempt};
pub use stale::{StaleAttempt, stale_for_attempt};
