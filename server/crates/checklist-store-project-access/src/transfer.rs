//! Scoped transfer operations. Stage readers resolve authenticated opaque
//! uploads. Only this component's ordinary-project mapper can create live rows.

mod access;

use checklist_store_project_transfer::{
    history, state,
    workflow::{admit, validate},
};

pub use checklist_store_project_transfer::service::Input;

use checklist_domain::{
    identity::{Audience, Permission},
    project_transfer::Method,
};
use checklist_store_admission::{
    AdmissionStore, Authorize, Receipt, RemovalScope, Scope,
    authority::check_caller,
};
use checklist_store_core::{Error, Lane, Primary};
use checklist_store_identity_access::{
    AgentAction, AgentCommand, AuthError, IdentityService, Mutation, OwnerCommand,
};
use checklist_store_projects::ReadError;
use serde_json::Value;
use std::sync::Arc;

#[derive(Clone)]
pub struct ProjectTransfer {
    primary: Arc<Primary>,
    admission: Arc<AdmissionStore>,
    identity: Arc<IdentityService>,
}

pub use checklist_store_project_transfer::service::StageReader;

impl ProjectTransfer {
    pub fn new(
        primary: Arc<Primary>,
        admission: Arc<AdmissionStore>,
        identity: Arc<IdentityService>,
    ) -> Self {
        Self {
            primary,
            admission,
            identity,
        }
    }

    pub async fn submit<'a>(
        &'a self,
        access: &'a str,
        project: &'a str,
        method: Method,
        args: &'a Value,
        mutation: Mutation<'a>,
    ) -> Result<Receipt, ReadError> {
        validate(method, project, args)?;
        if method == Method::Receipt {
            return Err(Error::InvalidInput.into());
        }
        match audience(access)? {
            Audience::Owner => Ok(self
                .owner_submit(access, project, method, args, mutation)
                .await?),
            Audience::Agent if method != Method::Export && mutation.signature.is_none() => Ok(self
                .identity
                .submit_agent_boxed(
                    access,
                    AgentCommand {
                        project,
                        action: action(method),
                        mutation,
                        args,
                    },
                    (project.to_owned(), method, args.clone()),
                    |db, (project, method, args)| Box::pin(admit(db, project, *method, args, None)),
                )
                .await?),
            Audience::Agent | Audience::Machine | Audience::Browser => {
                Err(Error::Unauthorized.into())
            }
        }
    }

    pub async fn receipt(
        &self,
        access: &str,
        project: &str,
        args: &Value,
    ) -> Result<Value, AuthError> {
        validate(Method::Receipt, project, args).map_err(|_| Error::InvalidInput)?;
        let id = args["receipt_id"].as_str().ok_or(Error::InvalidInput)?;
        if audience(access)? == Audience::Agent {
            return self.agent_receipt(access, project, id).await;
        }
        let (mut db, current) = self.primary.begin(Lane::Snapshot).await?;
        let subject = self
            .identity
            .check_access(&mut db, access, Audience::Owner, current.authority_epoch)
            .await?;
        let generation = checklist_store_identity_access::owner::snapshot_owner_grant_generation(
            &mut db,
            project,
            subject.issuer_id(),
        )
        .await?;
        check_caller(
            &mut db,
            current.authority_epoch,
            subject.caller(),
            Scope::Project {
                id: project,
                grant_generation: generation,
            },
        )
        .await?;
        let result = history::receipt(&mut db, project, id).await?;
        db.commit().await.map_err(Error::from)?;
        Ok(result)
    }

    /// Shared admission owns the recorded issuer, operation/lease identity and
    /// removal epoch. It rechecks those fences before publishing any result.
    pub async fn finish(
        &self,
        input: Input<'_>,
        policy: &impl Authorize,
        stages: &impl StageReader,
    ) -> Result<(), Error> {
        checklist_store_project_transfer::service::Transfer {
            primary: &self.primary,
            admission: &self.admission,
        }
        .finish(input, policy, stages)
        .await
    }
}

pub fn action(method: Method) -> AgentAction {
    AgentAction {
        method: method.name(),
        capability: method.name(),
        role: "worker",
        permission: if method == Method::Receipt {
            Permission::Read
        } else {
            Permission::Write
        },
    }
}

fn audience(access: &str) -> Result<Audience, AuthError> {
    if checklist_store_core::is_owner_token(access) {
        Ok(Audience::Owner)
    } else if access.starts_with("agent.access.") {
        Ok(Audience::Agent)
    } else {
        Err(AuthError::Unauthenticated)
    }
}
