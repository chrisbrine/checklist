//! Current installation designation and the pinned native recipient binding.
use crate::routing;
pub use checklist_store_core::routing_core::designation::{Designation, request_designation};
use checklist_store_projects::Fault;
use sqlx::PgConnection;

pub async fn current(
    db: &mut PgConnection,
    session: &str,
    generation: Option<i64>,
    capability: Option<&str>,
) -> Result<Option<(Designation, routing::LiveSession)>, Fault> {
    checklist_store_core::routing_core::designation::current(db, session, generation, capability)
        .await
        .map_err(Fault::Store)
}

/// The current designation as a plain read of the caller's snapshot, for reports such
/// as `service_info` that fence no effect (CL-532). It takes no row lock, so it never
/// waits for, or fails on, a concurrent designate, revoke or applied answer.
pub async fn current_read(
    db: &mut PgConnection,
    session: &str,
    generation: i64,
    capability: Option<&str>,
) -> Result<Option<(Designation, routing::LiveSession)>, Fault> {
    checklist_store_core::routing_core::designation::current_read(
        db, session, generation, capability,
    )
    .await
    .map_err(Fault::Store)
}
