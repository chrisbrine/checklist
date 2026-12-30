use crate::assembly::{
    audience, authorization::check_verified_agent_project, compatibility::CompatibilityWrite,
};
use checklist_domain::identity::Audience;
use checklist_store_admission::{
    Access, Authorize, Caller, Command, CommandDigest, Receipt, RemovalScope, Scope,
};
use checklist_store_core::{Error, lock_project_work};
use checklist_store_identity_access::{
    AgentAction, CommandFuture, IdentityService, Mutation, OwnerCommand, Subject,
    owner::credential_identity,
};
use checklist_store_projects::{Actor, ReadError};
use serde_json::Value;
use sqlx::PgConnection;

pub(crate) fn compatibility_write<'a>(
    service: &'a IdentityService,
    request: CompatibilityRequest<'a>,
) -> futures_util::future::BoxFuture<'a, Result<Receipt, ReadError>> {
    Box::pin(async move {
        if audience(request.access)? == Audience::Owner {
            compatibility_owner(service, &request).await
        } else {
            compatibility_agent(service, &request).await
        }
    })
}

fn compatibility_input(
    service: &IdentityService,
    request: &CompatibilityRequest<'_>,
    subject: Option<&Subject>,
    role: &'static str,
) -> CompatibilityWrite {
    let actor = Actor {
        principal: subject.map_or_else(String::new, |s| s.principal().to_owned()),
        issuer: subject.map_or_else(String::new, |s| s.issuer_id().to_owned()),
        generation: subject.map_or(0, Subject::generation),
        key_version: service.key_version(),
        proof: None,
        command_id: request.mutation.command_id.to_owned(),
    };
    CompatibilityWrite {
        project: request.project.to_owned(),
        method: request.method,
        args: request.args.clone(),
        actor,
        store: service.primary().identity(),
        epoch: subject.map_or(0, Subject::authority_epoch),
        role,
    }
}

async fn compatibility_owner(
    service: &IdentityService,
    request: &CompatibilityRequest<'_>,
) -> Result<Receipt, ReadError> {
    if request.method == "session_update" {
        return Err(Error::Unauthorized.into());
    }
    let input = compatibility_input(service, request, None, "owner");
    Ok(service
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
    service: &IdentityService,
    request: &CompatibilityRequest<'_>,
) -> Result<Receipt, ReadError> {
    if request.mutation.signature.is_some() {
        return Err(Error::InvalidInput.into());
    }
    let (subject, action, grant_generation) = service
        .authorize_project_actions(request.access, request.project, request.actions)
        .await?;
    let input = compatibility_input(service, request, Some(&subject), action.role);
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
        identity: service,
        access: request.access,
        project: request.project,
        action,
    };
    Ok(service
        .admission()
        .submit(&command, &authority, async move |db| {
            let input = input.clone();
            let run: CommandFuture<'_> = Box::pin(async move { input.apply(db).await });
            run.await
        })
        .await?)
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
        if scope.project() != Some(self.project)
            || !matches!(access, Access::Command { method } if method == self.action.method)
        {
            return Err(Error::Unauthorized);
        }
        let subject = self
            .identity
            .verify_issuer_caller(db, self.access, Audience::Agent, caller)
            .await?;
        check_verified_agent_project(db, &credential_identity(&subject), scope, self.action).await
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
