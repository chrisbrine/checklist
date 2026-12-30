//! PostgreSQL transactions, installation identity and migration ledger.

mod browser_owner;
mod browser_validator;
mod error;
mod fence;
mod installation;
pub mod postgres;

pub use browser_owner::{
    VerifiedBrowserOwner, current_browser_claim_token, current_browser_owner,
    effective_claim_token, is_browser_owner_token, is_owner_token, with_browser_claim_token,
    with_verified_browser_owner,
};
pub use browser_validator::validator_tag;
pub use error::{AuthError, Error, SqlState, is_lock_contention_sqlstate};
pub use fence::{
    PoolBeginMetrics, begin_exclusive, begin_shared, lock_project_work, lock_projects_work,
    lock_record_order, retry_discovery, try_lock_project_work,
};
pub use installation::{
    Identity, InitialMode, Installation, Lane, check_identity, configure_migrator, initialize,
    migrate,
};

mod primary;

pub use primary::Primary;

pub use checklist_domain::agent_actions;
pub mod command_id;
pub mod cursors;
pub mod events;
pub mod evidence_mismatch;
pub mod integration_hooks;
pub mod media_round_refusal;
pub mod next_actions;
pub mod payload;
pub mod queues;
pub mod request_scope;
pub mod routing_core;
pub mod ticket_batch;

mod cutover_marks;

pub use cutover_marks::{mark_external, mark_semantic};

/// Signed owner proof headers extracted at the HTTP edge for command admission.
pub struct OwnerHeaders {
    pub device_id: String,
    pub challenge_id: uuid::Uuid,
    pub signature: checklist_domain::identity::Signature,
}

/// Evaluate a retained owner inbox draft inside the caller's snapshot.
pub type DraftReadiness = for<'a> fn(
    &'a mut sqlx::PgConnection,
    &'a str,
    &'a str,
    &'a str,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<bool, Error>> + Send + 'a>,
>;

/// Join a broker session's primary binding and its target project grant ($1).
/// Queries check the returned workspace or the signed container-wide approval.
pub const BROKER_PROJECT_BINDING: &str = include_str!("broker_project_binding.sql");
