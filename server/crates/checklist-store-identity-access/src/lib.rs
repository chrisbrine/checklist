//! Credential-bound admission for store services scoped to a verified primary.

pub mod assembly;
pub mod broker;
pub mod browser;
mod container_workspace;
mod credential_routes;
mod inbox_snapshot;
mod mcp_auth;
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
pub use credential_routes::Subject;
pub use owner::{
    AgentAction, AgentCommand, CommandFuture, Mutation, OwnerCommand, OwnerHeaders, VerifiedOwner,
    WorkflowPrepare,
};

/// Snapshot and cursor types for credential-bound resource projections.
pub mod activity {
    use checklist_domain::identity::Audience;
    use checklist_store_activity_service::activity::mint_changes_continuation;
    pub use checklist_store_activity_service::activity::{
        ActivityRequest, ActivitySubject, AuthorizeActivity, ChangesCursorOrigin,
        ChangesScopeTarget, Coverage, Cursor, CursorKey, prepare_covered_bootstrap,
    };
    use checklist_store_core::Error;
    use checklist_store_projects::ReadError;
    use serde_json::{Value, json};
    use sqlx::PgConnection;

    pub async fn mint_scoped_changes_continuation(
        ctx: &crate::assembly::ReadContext<'_>,
        db: &mut PgConnection,
        (access, aud): (&str, Audience),
        key: &CursorKey,
        (target, origin): (ChangesScopeTarget<'_>, ChangesCursorOrigin),
    ) -> Result<Value, ReadError> {
        let project = match target {
            ChangesScopeTarget::Task { project_id, .. }
            | ChangesScopeTarget::Triage { project_id, .. } => Some(project_id),
            ChangesScopeTarget::MyWork { project_id, .. } => project_id,
        };
        let req = ActivityRequest {
            method: "changes_list",
            project,
        };
        let cov = match ctx.authorize_activity(db, access, aud, req).await {
            Ok(c) if aud == Audience::Owner || !c.project_ids().is_empty() => Some(c),
            Ok(_) | Err(Error::Unauthorized) => None,
            Err(e) => return Err(e.into()),
        };
        mint_changes_continuation(
            db,
            cov.as_ref(),
            ctx.primary.identity(),
            key,
            target,
            origin,
        )
        .await
    }

    pub async fn workspace_projects(
        db: &mut PgConnection,
        projects: Vec<&str>,
    ) -> Result<Value, Error> {
        let rows: Vec<Value> = sqlx::query_scalar(
            "SELECT jsonb_build_object('id',id,'project_id',id,'name',name,'revision',revision,
             'key_prefix',key_prefix,'archived',archived,'context_revision',context_revision)
         FROM checklist.projects WHERE id::text=ANY($1) AND NOT archived ORDER BY storage_order",
        )
        .bind(projects)
        .fetch_all(db)
        .await?;
        Ok(json!({"projects":rows}))
    }
}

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

    pub fn primary(&self) -> &Arc<Primary> {
        &self.primary
    }

    pub fn admission(&self) -> &Arc<AdmissionStore> {
        &self.admission
    }

    pub fn key_version(&self) -> i32 {
        self.key_version
    }

    pub fn credentials(&self) -> &CredentialsStore {
        &self.credentials
    }

    pub fn read_context(&self) -> assembly::ReadContext<'_> {
        assembly::ReadContext {
            primary: &self.primary,
            credentials: self.credentials(),
        }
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
        let (identity, action, generation) = assembly::mcp_auth::authorize_project_actions(
            &self.read_context(),
            self.primary_id(),
            access,
            project,
            actions,
        )
        .await?;
        Ok((Subject::from_credential(identity)?, action, generation))
    }
}
