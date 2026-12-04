//! Authenticated compatibility boundary for native desktop services.
use super::{AgentAction, AuthError, IdentityService, Subject, owner::check_agent_project};
use checklist_domain::identity::{Audience, Permission};
use checklist_store_admission::Scope;
use checklist_store_core::lock_project_work;
use checklist_store_core::{Error, Lane};
use checklist_store_native_service::desktop_observations::{
    self as service, CallerSnapshot, DesktopTransaction, NativePolicy, Recipient,
};
pub use checklist_store_native_service::desktop_observations::{
    ClaudeStatus, DeliveryResult, DesktopProvider, FailedObservationWrite, Followup, LeaseAction,
    Observation, ObservationFailureReceipt, OpenOutcome, ProcessProof, RegistryProof, RelayResult,
    Target,
};
use serde_json::Value;
use sqlx::{PgConnection, Postgres, Transaction};
use uuid::Uuid;
impl IdentityService {
    pub(super) async fn desktop_transaction(
        &self,
        bearer: &str,
        target: &Target,
        lock_project: bool,
    ) -> Result<(Transaction<'static, Postgres>, Subject, i64), AuthError> {
        // Check authentication before discovering or locking project work.
        let machine = self.authenticate(bearer, Audience::Machine).await?;
        target.check()?;
        let (mut tx, installation) = self.primary.begin(Lane::Write).await?;
        if lock_project {
            lock_project_work(&mut tx, &target.project_id)
                .await
                .map_err(|error| match error {
                    Error::NotFound => Error::Unauthorized,
                    error => error,
                })?;
        }
        Ok((tx, machine, installation.authority_epoch))
    }
}
impl IdentityService {
    pub(super) async fn desktop_context(
        &self,
        bearer: &str,
        target: &Target,
        lock_project: bool,
    ) -> Result<DesktopTransaction, AuthError> {
        let (tx, machine, epoch) = self
            .desktop_transaction(bearer, target, lock_project)
            .await?;
        Ok(DesktopTransaction {
            tx,
            machine: CallerSnapshot {
                id: machine.issuer_id().into(),
                principal: machine.principal().into(),
                generation: machine.generation(),
                epoch: machine.authority_epoch(),
            },
            epoch,
        })
    }
    pub async fn desktop_lease(
        &self,
        bearer: &str,
        target: &Target,
        action: LeaseAction,
    ) -> Result<Value, AuthError> {
        let context = self.desktop_context(bearer, target, true).await?;
        Ok(service::desktop_lease(context, target, action, &Policy).await?)
    }
    pub async fn desktop_result(
        &self,
        bearer: &str,
        target: &Target,
        id: Uuid,
        result: &DeliveryResult,
    ) -> Result<Value, AuthError> {
        let context = self.desktop_context(bearer, target, true).await?;
        Ok(service::desktop_result(context, target, id, result).await?)
    }
    pub async fn desktop_observation(
        &self,
        bearer: &str,
        target: &Target,
        observation: Observation,
    ) -> Result<Value, AuthError> {
        let lock_project = !matches!(observation, Observation::Closure { .. });
        let context = self.desktop_context(bearer, target, lock_project).await?;
        Ok(service::desktop_observation(context, target, observation, &Policy).await?)
    }
}
struct Policy;
impl NativePolicy for Policy {
    async fn require_worker_action(
        &self,
        db: &mut PgConnection,
        recipient: &Recipient,
        project: &str,
    ) -> Result<(), Error> {
        let subject = Subject::from_credential(checklist_store_identity::CredentialIdentity {
            audience: Audience::Agent,
            id: recipient.subject.id.clone(),
            principal: recipient.subject.principal.clone(),
            generation: recipient.subject.generation,
            epoch: recipient.subject.epoch,
        });
        check_agent_project(
            db,
            &subject,
            Scope::Project {
                id: project,
                grant_generation: recipient.grant_generation,
            },
            AgentAction {
                method: "message_send",
                capability: "message_send",
                role: "worker",
                permission: Permission::Write,
            },
        )
        .await
    }
}
