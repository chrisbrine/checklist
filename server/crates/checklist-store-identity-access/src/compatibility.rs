use super::{AgentAction, CommandFuture, IdentityService, Mutation, OwnerCommand};
use checklist_domain::identity::Audience;
use checklist_store_admission::{
    Access, Authorize, Caller, Command, CommandDigest, Receipt, RemovalScope, Scope,
};
use checklist_store_core::{Error, lock_project_work};
use checklist_store_identity_service::assembly::{
    audience, authorization::check_verified_agent_project, compatibility::CompatibilityWrite,
};
use checklist_store_projects::{Actor, ReadError};
use serde_json::Value;
use sqlx::PgConnection;

impl IdentityService {
    pub fn compatibility_write<'a>(
        &'a self,
        request: CompatibilityRequest<'a>,
    ) -> futures_util::future::BoxFuture<'a, Result<Receipt, ReadError>> {
        Box::pin(async move {
            if audience(request.access)? == Audience::Owner {
                self.compatibility_owner(&request).await
            } else {
                self.compatibility_agent(&request).await
            }
        })
    }

    fn compatibility_input(
        &self,
        request: &CompatibilityRequest<'_>,
        actor: Actor,
    ) -> CompatibilityWrite {
        CompatibilityWrite {
            project: request.project.to_owned(),
            method: request.method,
            args: request.args.clone(),
            actor,
            store: self.primary.identity(),
            epoch: 0,
            role: "owner",
        }
    }

    async fn compatibility_owner(
        &self,
        request: &CompatibilityRequest<'_>,
    ) -> Result<Receipt, ReadError> {
        if request.method == "session_update" {
            return Err(Error::Unauthorized.into());
        }
        let input = self.compatibility_input(
            request,
            Actor {
                principal: String::new(),
                issuer: String::new(),
                generation: 0,
                key_version: self.key_version,
                proof: None,
                command_id: request.mutation.command_id.to_owned(),
            },
        );
        Ok(self
            .submit_owner_with_work_fence(
                request.access,
                OwnerCommand {
                    method: request.method,
                    project: Some(request.project),
                    command_id: request.mutation.command_id,
                    admission: request.mutation.admission,
                    signature: request.mutation.signature,
                    args: request.args,
                    legacy_digest: None,
                    removal_scope: RemovalScope::Project,
                    removes_content: false,
                },
                true,
                move |db, owner| {
                    let mut input = input.clone();
                    input.actor.principal = owner.principal().to_owned();
                    input.actor.proof = Some(owner.proof_id());
                    Box::pin(async move { input.apply(db).await })
                },
            )
            .await?)
    }

    async fn compatibility_agent(
        &self,
        request: &CompatibilityRequest<'_>,
    ) -> Result<Receipt, ReadError> {
        if request.mutation.signature.is_some() {
            return Err(Error::InvalidInput.into());
        }
        let (subject, action, grant_generation) = self
            .authorize_project_actions(request.access, request.project, request.actions)
            .await?;
        let mut input = self.compatibility_input(
            request,
            Actor {
                principal: subject.principal().to_owned(),
                issuer: subject.issuer_id().to_owned(),
                generation: subject.generation(),
                key_version: self.key_version,
                proof: None,
                command_id: request.mutation.command_id.to_owned(),
            },
        );
        input.role = action.role;
        input.epoch = subject.authority_epoch();
        let command = Command {
            caller: subject.caller(),
            scope: Scope::Project {
                id: request.project,
                grant_generation,
            },
            method: request.method,
            wire_id: request.mutation.command_id,
            proof: request.mutation.admission,
            digest: CommandDigest::from_normalized(
                request.method,
                Some(request.project),
                request.args,
            )?,
            legacy_digest: None,
            removal_scope: RemovalScope::Project,
            removes_content: false,
        };
        let authority = CompatibilityAuthority {
            identity: self,
            access: request.access,
            project: request.project,
            action,
        };
        Ok(self
            .admission
            .submit(&command, &authority, async move |db| {
                let input = input.clone();
                let run: CommandFuture<'_> = Box::pin(async move { input.apply(db).await });
                run.await
            })
            .await?)
    }
}

struct CompatibilityAuthority<'a> {
    identity: &'a IdentityService,
    access: &'a str,
    project: &'a str,
    action: AgentAction,
}

impl Authorize for CompatibilityAuthority<'_> {
    fn prepares_new(&self) -> bool {
        true
    }

    async fn prepare_new(&self, db: &mut PgConnection) -> Result<(), Error> {
        lock_project_work(db, self.project).await
    }

    async fn authorize(
        &self,
        db: &mut PgConnection,
        caller: Caller<'_>,
        scope: Scope<'_>,
        access: Access<'_>,
    ) -> Result<(), Error> {
        let Caller::Issuer {
            id,
            principal,
            generation,
            authority_epoch,
            ..
        } = caller
        else {
            return Err(Error::Unauthorized);
        };
        if scope.project() != Some(self.project)
            || !matches!(access, Access::Command { method } if method == self.action.method)
        {
            return Err(Error::Unauthorized);
        }
        let subject = self
            .identity
            .check_access(db, self.access, Audience::Agent, authority_epoch)
            .await?;
        if subject.issuer_id() != id
            || subject.principal() != principal
            || subject.generation() != generation
        {
            return Err(Error::Unauthorized);
        }
        check_verified_agent_project(
            db,
            &super::owner::credential_identity(&subject),
            scope,
            self.action,
        )
        .await
    }
}

pub struct CompatibilityRequest<'a> {
    pub access: &'a str,
    pub project: &'a str,
    pub method: &'static str,
    pub actions: &'a [AgentAction],
    pub args: &'a Value,
    pub mutation: Mutation<'a>,
}
