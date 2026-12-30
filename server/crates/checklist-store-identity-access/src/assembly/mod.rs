//! Low-level identity authorization, MCP auth, session views and attachment source reads.

mod activity_authorization;
pub mod attachment_sources;
pub mod authorization;
pub mod file_scopes;
pub mod live_actions;
pub mod mcp_auth;
pub mod reenrollment;
pub mod session_views;

use authorization::grants;
pub use authorization::{AgentAction, AgentScope};
use checklist_domain::identity::{Audience, Permission};
use checklist_store_admission::Caller;
use checklist_store_core::{AuthError, Error, Primary};
use checklist_store_identity::{CredentialIdentity, CredentialsStore};
use sqlx::PgConnection;
use uuid::Uuid;

pub struct ReadContext<'a> {
    pub primary: &'a Primary,
    pub credentials: &'a CredentialsStore,
}

pub fn caller(subject: &CredentialIdentity) -> Caller<'_> {
    Caller::Issuer {
        principal: &subject.principal,
        id: &subject.id,
        generation: subject.generation,
        authority_epoch: subject.epoch,
        kind: subject
            .native_issuer_kind()
            .unwrap_or(checklist_store_admission::IssuerKind::AgentSession),
    }
}

impl ReadContext<'_> {
    pub async fn scoped_snapshot(
        &self,
        access: &str,
        audience: Audience,
    ) -> Result<
        (
            sqlx::Transaction<'static, sqlx::Postgres>,
            CredentialIdentity,
        ),
        AuthError,
    > {
        let (mut tx, state) = self
            .primary
            .begin(checklist_store_core::Lane::Snapshot)
            .await?;
        let subject = self
            .credentials
            .check_access(&mut tx, access, audience, state.authority_epoch)
            .await?;
        Ok((tx, subject))
    }
}

pub fn audience(access: &str) -> Result<Audience, AuthError> {
    if checklist_store_core::is_owner_token(access) {
        Ok(Audience::Owner)
    } else if access.starts_with("agent.access.") {
        Ok(Audience::Agent)
    } else {
        Err(AuthError::Unauthenticated)
    }
}
