//! Cause-differentiated `STALE_CLAIM` classification and claim closure helpers (CL-839).

mod closure;
mod stale;

pub use closure::{
    ChangesSincePriorInput, PriorCheckpoint, attach_final_report, check_closure_action,
    check_expected_revision, checkpoint_event_payload, closure_observation_ref, closure_reply,
    continuation, credential_reply, format_changes_since_prior, parse_credential_args,
    populate_checkpoint_reply, recovery_details_json, unproved,
};
pub use stale::{
    StaleAttempt, can_resume_returned, claim_conflict_fault, credential_stale_fault,
    matches_owner_attempt, revision_mismatch_fault, stale_for_attempt,
};
