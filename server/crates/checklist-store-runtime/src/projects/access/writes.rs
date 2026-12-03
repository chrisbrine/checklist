use super::*;

impl IdentityService {
    pub fn write_project_resource<'a>(
        &'a self,
        access: &'a str,
        method: &'static str,
        project: Option<&'a str>,
        args: &'a Value,
        mutation: Mutation<'a>,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<Receipt, AuthError>> + Send + 'a>> {
        Box::pin(async move {
            let audience = request_audience(access)?;
            let subject = self.authenticate(access, audience).await?;
            let actor = self.project_write_actor(&subject, mutation.command_id)?;
            if audience == Audience::Owner {
                return self
                    .write_project_owner(ProjectOwnerRequest {
                        access,
                        method,
                        project,
                        args,
                        mutation,
                        actor,
                    })
                    .await;
            }
            let project = project.ok_or(Error::Unauthorized)?;
            if mutation.signature.is_some() {
                return Err(Error::InvalidInput.into());
            }
            let apply = AgentWrite {
                method,
                project: project.to_owned(),
                args: args.clone(),
                actor,
            };
            let receipt = self
                .submit_project_agent(
                    access,
                    super::super::AgentCommand {
                        project,
                        action: action(method, Permission::Write),
                        args,
                        mutation,
                    },
                    move |db| apply.run(db),
                )
                .await?;
            self.inline_project_receipt(access, audience, Some(project), receipt)
                .await
        })
    }

    fn project_write_actor(
        &self,
        subject: &super::super::Subject,
        command_id: &str,
    ) -> Result<Actor, Error> {
        let command_id = command_id
            .parse::<crate::admission::CommandId>()?
            .to_string();
        Ok(Actor {
            principal: subject.principal().to_owned(),
            issuer: subject.issuer_id().to_owned(),
            generation: subject.generation(),
            key_version: self.key_version,
            proof: None,
            command_id,
        })
    }

    async fn write_project_owner(
        &self,
        input: ProjectOwnerRequest<'_>,
    ) -> Result<Receipt, AuthError> {
        let ProjectOwnerRequest {
            access,
            method,
            project,
            args,
            mutation,
            actor,
        } = input;
        let command = OwnerCommand {
            method,
            project,
            command_id: mutation.command_id,
            admission: mutation.admission,
            signature: mutation.signature,
            args,
            legacy_digest: None,
            removal_scope: if project.is_some() {
                RemovalScope::Project
            } else {
                RemovalScope::Store
            },
            removes_content: method == "epic_delete",
        };
        let input = OwnerWrite {
            method,
            project: project.map(str::to_owned),
            args: args.clone(),
            actor,
            t3_origin: self.t3_origin().cloned(),
        };
        let prepare_work = method == "project_edit"
            && (args.get("ticket_cleanup").is_some() || args.get("work_health_settings").is_some());
        let receipt = self
            .submit_owner_with_work_fence(access, command, prepare_work, move |db, proof| {
                Box::pin(apply_owner(db, input.clone(), proof))
            })
            .await?;
        let command_id = receipt.command_id.clone();
        self.inline_project_receipt(access, Audience::Owner, project, receipt)
            .await
            .map_err(|error| Error::receipt_unavailable(&command_id, error.into()).into())
    }

    async fn submit_project_agent<F>(
        &self,
        access: &str,
        command: super::super::AgentCommand<'_>,
        mut apply: F,
    ) -> Result<Receipt, AuthError>
    where
        F: for<'db> FnMut(&'db mut sqlx::PgConnection) -> super::super::CommandFuture<'db> + Send,
    {
        let super::super::AgentCommand {
            project,
            action,
            mutation,
            args,
        } = command;
        let method = action.method;
        super::super::validate_args(args)?;
        let (subject, scope) = self
            .subject_scope(access, Audience::Agent, Some(project))
            .await?;
        let policy = super::super::Policy {
            service: self,
            access,
            authority: super::super::Authority::Agent(Some(action)),
            preparation: None,
        };
        let stored = crate::admission::Command {
            caller: subject.caller(),
            scope,
            method,
            wire_id: mutation.command_id,
            proof: mutation.admission,
            digest: crate::admission::CommandDigest::from_normalized(method, Some(project), args)?,
            legacy_digest: None,
            removal_scope: RemovalScope::Project,
            removes_content: method == "epic_delete",
        };
        self.store
            .submit(&stored, &policy, async move |db| apply(db).await)
            .await
            .map_err(AuthError::from)
    }
}
struct AgentWrite {
    method: &'static str,
    project: String,
    args: Value,
    actor: Actor,
}

impl AgentWrite {
    fn run<'db>(&self, db: &'db mut sqlx::PgConnection) -> super::super::CommandFuture<'db> {
        let Self {
            method,
            project,
            args,
            actor,
        } = self;
        let (method, project, args, actor) =
            (*method, project.clone(), args.clone(), actor.clone());
        Box::pin(async move { projects::write(db, method, Some(&project), &args, &actor).await })
    }
}

#[derive(Clone)]
struct OwnerWrite {
    method: &'static str,
    project: Option<String>,
    args: Value,
    actor: Actor,
    t3_origin: Option<checklist_domain::identity::Origin>,
}

async fn apply_owner(
    db: &mut sqlx::PgConnection,
    mut input: OwnerWrite,
    proof: super::super::VerifiedOwner,
) -> Result<crate::admission::TransactionWork<crate::admission::CommandOutcome>, Error> {
    input.actor.proof = Some(proof.proof_id());
    input.actor.principal = proof.principal().to_owned();
    projects::write_with_origin(
        db,
        input.method,
        input.project.as_deref(),
        &input.args,
        &input.actor,
        input.t3_origin.as_ref(),
    )
    .await
}

struct ProjectOwnerRequest<'a> {
    access: &'a str,
    method: &'static str,
    project: Option<&'a str>,
    args: &'a Value,
    mutation: Mutation<'a>,
    actor: Actor,
}
