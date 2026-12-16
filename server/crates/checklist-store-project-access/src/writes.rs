use super::*;

impl ProjectAccess<'_> {
    pub fn write_project_resource<'a>(
        &'a self,
        access: &'a str,
        method: &'static str,
        project: Option<&'a str>,
        args: &'a Value,
        mutation: Mutation<'a>,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<Receipt, AuthError>> + Send + 'a>> {
        Box::pin(async move {
            self.run_write_project_resource(access, method, project, args, mutation)
                .await
        })
    }

    async fn run_write_project_resource(
        &self,
        access: &str,
        method: &'static str,
        project: Option<&str>,
        args: &Value,
        mutation: Mutation<'_>,
    ) -> Result<Receipt, AuthError> {
        let audience = request_audience(access)?;
        if audience == Audience::Owner {
            let subject = self.identity.authenticate(access, audience).await?;
            let actor = self.project_write_actor(&subject, mutation.command_id)?;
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
        let prepared = self.prepare_agent_write(access, method, project, &mutation).await?;
        let receipt = self.submit_agent_write(access, method, args, mutation, &prepared).await?;
        self.inline_project_receipt(access, audience, Some(&prepared.1), receipt).await
    }

    async fn submit_agent_write(
        &self,
        access: &str,
        method: &'static str,
        args: &Value,
        mutation: Mutation<'_>,
        (subject, project, scope, action): &(Subject, String, Option<i64>, AgentAction),
    ) -> Result<Receipt, AuthError> {
        let actor = self.project_write_actor(subject, mutation.command_id)?;
        let apply = AgentWrite { method, project: project.clone(), args: args.clone(), actor };
        let hooks = self.hooks;
        let command = AgentCommand { project, action: *action, args, mutation };
        let prepare_work = projects::guards_project_settings(method);
        let Some(grant_generation) = *scope else {
            return self
                .identity
                .submit_project_agent(access, command, prepare_work, move |db| apply.run(db, hooks))
                .await;
        };
        let command_scope = Scope::Project { id: project, grant_generation };
        self.identity
            .submit_project_agent_scoped(access, command, (subject, command_scope), prepare_work, move |db| {
                apply.run(db, hooks)
            })
            .await
    }

    async fn prepare_agent_write(
        &self,
        access: &str,
        method: &'static str,
        project: Option<&str>,
        mutation: &Mutation<'_>,
    ) -> Result<(Subject, String, Option<i64>, AgentAction), AuthError> {
        if let Some(fast) = self.try_fast_agent_write(access, method, project, mutation).await? {
            return Ok(fast);
        }
        let subject = self.identity.authenticate(access, Audience::Agent).await?;
        let _ = self.project_write_actor(&subject, mutation.command_id)?;
        let project = self.agent_write_project(access, method, project).await?;
        if mutation.signature.is_some() {
            return Err(Error::InvalidInput.into());
        }
        let action = if method == "task_create" {
            self.identity.agent_project_action(access, &project, &project_write_actions(method)).await?
        } else {
            action(method, Permission::Write)
        };
        Ok((subject, project, None, action))
    }

    async fn try_fast_agent_write(
        &self,
        access: &str,
        method: &'static str,
        project: Option<&str>,
        mutation: &Mutation<'_>,
    ) -> Result<Option<(Subject, String, Option<i64>, AgentAction)>, AuthError> {
        let valid_command = mutation.command_id.parse::<checklist_store_admission::CommandId>().is_ok();
        let Some(project) = project.filter(|_| method != "project_create" && mutation.signature.is_none() && valid_command) else {
            return Ok(None);
        };
        if method == "task_create" {
            let (subject, action, grant) = self
                .identity
                .authorize_project_actions(access, project, &project_write_actions(method))
                .await?;
            return Ok(Some((subject, project.to_owned(), Some(grant), action)));
        }
        let (subject, scope) = self.identity.agent_project_scope(access, project).await?;
        let grant = match scope {
            Scope::Project { grant_generation, .. } => Some(grant_generation),
            Scope::Installation => None,
        };
        Ok(Some((subject, project.to_owned(), grant, action(method, Permission::Write))))
    }

    /// The project that admits an agent write. A new project has no grant yet,
    /// so `project_create` is admitted under the caller's own project.
    async fn agent_write_project(
        &self,
        access: &str,
        method: &str,
        project: Option<&str>,
    ) -> Result<String, AuthError> {
        match project {
            // The caller never selects the admitting project of a new project.
            Some(_) if method == "project_create" => Err(Error::InvalidInput.into()),
            Some(project) => Ok(project.to_owned()),
            None if method == "project_create" => {
                // The project of the caller's own live workspace binding.
                let (home, _) = self.identity.agent_catalog_permissions(access, &[]).await?;
                Ok(home.ok_or(Error::Unauthorized)?)
            }
            None => Err(Error::Unauthorized.into()),
        }
    }

    fn project_write_actor(&self, subject: &Subject, command_id: &str) -> Result<Actor, Error> {
        let command_id = command_id
            .parse::<checklist_store_admission::CommandId>()?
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
            t3_origin: self.origin.cloned(),
        };
        let prepare_work = projects::guards_project_settings(method)
            || (method == "project_edit"
                && (args.get("ticket_cleanup").is_some()
                    || args.get("work_health_settings").is_some()));
        let hooks = self.hooks;
        let receipt = self
            .identity
            .submit_owner_with_work_fence(access, command, prepare_work, move |db, proof| {
                Box::pin(apply_owner(db, input.clone(), proof, hooks))
            })
            .await?;
        let command_id = receipt.command_id.clone();
        self.inline_project_receipt(access, Audience::Owner, project, receipt)
            .await
            .map_err(|error| Error::receipt_unavailable(&command_id, error.into()).into())
    }
}
struct AgentWrite {
    method: &'static str,
    project: String,
    args: Value,
    actor: Actor,
}

impl AgentWrite {
    fn run<'db>(
        &self,
        db: &'db mut sqlx::PgConnection,
        hooks: &'static dyn ProjectHooks,
    ) -> CommandFuture<'db> {
        let Self {
            method,
            project,
            args,
            actor,
        } = self;
        let (method, project, args, actor) =
            (*method, project.clone(), args.clone(), actor.clone());
        Box::pin(async move {
            projects::write(
                db,
                method,
                Some(&project),
                &args,
                projects::Context {
                    actor: &actor,
                    origin: None,
                    hooks,
                },
            )
            .await
        })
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
    proof: VerifiedOwner,
    hooks: &'static dyn ProjectHooks,
) -> Result<TransactionWork<checklist_store_admission::CommandOutcome>, Error> {
    input.actor.proof = Some(proof.proof_id());
    input.actor.principal = proof.principal().to_owned();
    projects::write_with_origin(
        db,
        input.method,
        input.project.as_deref(),
        &input.args,
        projects::Context {
            actor: &input.actor,
            origin: input.t3_origin.as_ref(),
            hooks,
        },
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

fn project_write_actions(method: &'static str) -> Vec<AgentAction> {
    let worker = action(method, Permission::Write);
    let mut actions = vec![worker];
    if method == "task_create" {
        actions.push(AgentAction {
            role: "reviewer",
            ..worker
        });
    }
    actions
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_grants_accept_both_roles_without_granting_project_administration() {
        let actions = project_write_actions("task_create");
        assert_eq!(
            actions.iter().map(|a| a.role).collect::<Vec<_>>(),
            ["worker", "reviewer"]
        );
        for action in actions {
            assert_eq!(action.method, "task_create");
            assert_eq!(action.capability, "task_create");
            assert!(action.permission == Permission::Write);
        }
        for method in [
            "project_edit",
            "task_edit",
            "project_archive",
            "epic_create",
            "epic_edit",
            "epic_delete",
            "status_create",
            "status_edit",
            "status_retire",
            "tag_create",
            "tag_edit",
            "tag_retire",
            "task_transition",
            "task_archive",
            "task_link",
            "relation_import",
            "task_bulk_edit",
            "task_bulk_undo",
            "group_membership",
        ] {
            assert_eq!(project_write_actions(method).len(), 1, "{method}");
            assert_eq!(project_write_actions(method)[0].role, "worker", "{method}");
        }
    }
}
