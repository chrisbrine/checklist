//! Signed media operation composition and worker execution.

pub mod browser_media;
pub mod media_authoring;
pub mod media_decisions;
pub mod media_intake;
mod required;

use checklist_domain::identity::Audience;
use checklist_store_identity_access::AuthError;
use checklist_store_media_authoring::Fault;

pub(crate) fn media_audience(
    access: &str,
    owner_ok: bool,
    worker_ok: bool,
) -> Result<Audience, Fault> {
    if checklist_store_core::is_owner_token(access) {
        owner_ok
            .then_some(Audience::Owner)
            .ok_or_else(|| Fault::rule("FORBIDDEN"))
    } else if access.starts_with("agent.access.") {
        worker_ok
            .then_some(Audience::Agent)
            .ok_or_else(|| Fault::rule("FORBIDDEN"))
    } else {
        Err(AuthError::Unauthenticated.into())
    }
}
