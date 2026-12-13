//! Credential-bound admission for store services scoped to a verified primary.

pub mod broker;
pub mod browser;
mod compatibility;
mod container_workspace;
mod credential_routes;
pub mod desktop_observations;
mod inbox_snapshot;
pub mod native_handoff;
pub mod owner;
mod pending_notes;
mod projections;
mod service_status;
pub mod source_capture;

use std::sync::Arc;

use checklist_domain::identity::{Audience, Origin};
use checklist_store_admission::AdmissionStore;
use checklist_store_core::{Error, Lane, Primary};
use checklist_store_identity::{CredentialsStore, pairing};
use sqlx::{Postgres, Transaction};

pub use checklist_store_identity::{
    ApprovedEnrollment, AuthError, Challenge, Credentials, OperatorAuthority, PairFinish,
    PairStart, ReauthenticateFinish, RefreshFinish,
};
pub use compatibility::CompatibilityRequest;
pub use credential_routes::Subject;
pub use owner::{
    AgentAction, AgentCommand, CommandFuture, Mutation, OwnerCommand, OwnerHeaders, VerifiedOwner,
};
pub use projections::bound_grants;

pub struct IdentityService {
    primary: Arc<Primary>,
    origin: Origin,
    admission: Arc<AdmissionStore>,
    credentials: Arc<CredentialsStore>,
    key_version: i32,
}

impl IdentityService {
    pub fn new(
        primary: Arc<Primary>,
        admission: Arc<AdmissionStore>,
        origin: Origin,
        verifier_key: &[u8; 32],
        key_version: i32,
    ) -> Result<(Self, OperatorAuthority), Error> {
        if key_version < 1 {
            return Err(Error::InvalidInput);
        }
        let (credentials, authority) =
            CredentialsStore::new(primary.clone(), origin.clone(), verifier_key, key_version)?;
        Ok((
            Self {
                primary,
                origin,
                admission,
                credentials: Arc::new(credentials),
                key_version,
            },
            authority,
        ))
    }

    pub fn credentials(&self) -> &CredentialsStore {
        &self.credentials
    }

    pub async fn scoped_snapshot(
        &self,
        access: &str,
        audience: Audience,
    ) -> Result<(Transaction<'static, Postgres>, Subject), AuthError> {
        self.snapshot(access, audience, false).await
    }

    /// With `observation`, the same credential check runs on a committed
    /// snapshot without the writer admission fence. Only reads use that; a
    /// mutation checks again under the fence.
    pub async fn snapshot(
        &self,
        access: &str,
        audience: Audience,
        observation: bool,
    ) -> Result<(Transaction<'static, Postgres>, Subject), AuthError> {
        let (mut tx, state) = if observation {
            self.primary.begin_observation().await?
        } else {
            self.primary.begin(Lane::Snapshot).await?
        };
        let subject = self
            .check_access(&mut tx, access, audience, state.authority_epoch)
            .await?;
        Ok((tx, subject))
    }

    /// Select an admitted role for the exact project. Admission rechecks the
    /// returned action under lock before any mutation is performed.
    pub async fn agent_project_action(
        &self,
        access: &str,
        project: &str,
        actions: &[AgentAction],
    ) -> Result<AgentAction, AuthError> {
        Ok(self
            .authorize_project_actions(access, project, actions)
            .await?
            .1)
    }

    pub async fn authorize_project_actions(
        &self,
        access: &str,
        project: &str,
        actions: &[AgentAction],
    ) -> Result<(Subject, AgentAction, i64), AuthError> {
        use checklist_store_identity_service::assembly::live_actions::live_agent_actions;
        let (mut tx, subject) = self.scoped_snapshot(access, Audience::Agent).await?;
        let live = live_agent_actions(&mut tx, subject.issuer_id(), Some(project))
            .await?
            .ok_or(Error::Unauthorized)?;
        let action = actions
            .iter()
            .copied()
            .find(|action| live.permits(*action))
            .ok_or(Error::Unauthorized)?;
        tx.commit().await?;
        Ok((subject, action, live.generation))
    }
}
