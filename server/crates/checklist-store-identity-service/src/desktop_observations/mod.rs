//! Authenticated compatibility boundary for native desktop services.
mod hints;
use checklist_domain::identity::{Audience, Permission};
use checklist_store_admission::Scope;
use checklist_store_core::{AuthError, Error, Lane, lock_project_work};
use checklist_store_identity_access::{
    AgentAction, IdentityService, Subject, owner::check_agent_project,
};
pub use checklist_store_native::desktop::HostDeliveryResult;
use checklist_store_native_service::desktop_observations::{
    self as service, CallerSnapshot, DesktopTransaction, NativePolicy, Recipient,
};
pub use checklist_store_native_service::desktop_observations::{
    ClaudeStatus, DeliveryResult, DesktopProvider, FailedObservationWrite, Followup, LeaseAction,
    Observation, ObservationFailureReceipt, OpenOutcome, ProcessProof, RegistryProof, RelayResult,
    Target,
};
pub use hints::{
    DeliveryHint, HintAuthority, HintPage, HintScope, check_delivery_hint_transport,
    delivery_hint_page, inactive_delivery_hint, open_delivery_hints,
};
use serde_json::Value;
use sqlx::PgConnection;
use uuid::Uuid;

pub(crate) async fn desktop_context<'a>(
    service: &'a IdentityService,
    bearer: &'a str,
    target: &Target,
    lock_project: bool,
) -> Result<(DesktopTransaction, DesktopPolicy<'a>), AuthError> {
    // Check authentication before discovering or locking project work.
    service.authenticate(bearer, Audience::Machine).await?;
    target.check()?;
    let (mut tx, installation) = service.primary().begin(Lane::Write).await?;
    if lock_project {
        lock_project_work(&mut tx, &target.project_id)
            .await
            .map_err(|error| match error {
                Error::NotFound => Error::Unauthorized,
                error => error,
            })?;
    }
    Ok((
        DesktopTransaction {
            tx,
            epoch: installation.authority_epoch,
        },
        DesktopPolicy { service, bearer },
    ))
}

pub async fn desktop_lease(
    service: &IdentityService,
    bearer: &str,
    target: &Target,
    action: LeaseAction,
) -> Result<Value, AuthError> {
    let (context, policy) = desktop_context(service, bearer, target, true).await?;
    service::desktop_lease(context, target, action, &policy).await
}

pub async fn desktop_result(
    service: &IdentityService,
    bearer: &str,
    target: &Target,
    id: Uuid,
    result: &DeliveryResult,
) -> Result<Value, AuthError> {
    let (context, policy) = desktop_context(service, bearer, target, true).await?;
    service::desktop_result(context, target, id, result, &policy).await
}

pub async fn host_delivery_result(
    service: &IdentityService,
    bearer: &str,
    id: &str,
    request: HostDeliveryResult,
) -> Result<Value, AuthError> {
    let delivery = Uuid::parse_str(id).map_err(|_| Error::InvalidInput)?;
    if delivery.is_nil() || delivery.to_string() != id {
        return Err(Error::InvalidInput.into());
    }
    match request {
        HostDeliveryResult::Desktop { target, effect } => {
            desktop_result(service, bearer, &target, delivery, &effect).await
        }
        HostDeliveryResult::Container {
            recipient_session_id,
            recipient_generation,
            container_result,
        } => {
            hints::container_delivery_result(
                service,
                bearer,
                delivery,
                (recipient_session_id, recipient_generation),
                container_result,
            )
            .await
        }
    }
}

pub async fn desktop_observation(
    service: &IdentityService,
    bearer: &str,
    target: &Target,
    observation: Observation,
) -> Result<Value, AuthError> {
    let lock_project = !matches!(observation, Observation::Closure { .. });
    let (context, policy) = desktop_context(service, bearer, target, lock_project).await?;
    service::desktop_observation(context, target, observation, &policy).await
}

pub(crate) struct DesktopPolicy<'a> {
    service: &'a IdentityService,
    bearer: &'a str,
}

impl NativePolicy for DesktopPolicy<'_> {
    async fn require_machine_access(
        &self,
        db: &mut PgConnection,
        epoch: i64,
    ) -> Result<CallerSnapshot, AuthError> {
        let machine = self
            .service
            .check_access(db, self.bearer, Audience::Machine, epoch)
            .await?;
        Ok(CallerSnapshot {
            id: machine.issuer_id().into(),
            principal: machine.principal().into(),
            generation: machine.generation(),
            epoch: machine.authority_epoch(),
        })
    }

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
        })?;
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
