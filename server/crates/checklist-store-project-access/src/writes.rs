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
            let audience = request_audience(access)?;
            let subject = self.identity.authenticate(access, audience).await?;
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
            let project: &str = &self.agent_write_project(access, method, project).await?;
            if mutation.signature.is_some() {
                return Err(Error::InvalidInput.into());
            }
            let action = if method == "task_create" {
                self.identity
                    .agent_project_action(access, project, &project_write_actions(method))
                    .await?
            } else {
                action(method, Permission::Write)
            };
            let apply = AgentWrite {
                method,
                project: project.to_owned(),
                args: args.clone(),
                actor,
            };
            let hooks = self.hooks;
            let receipt = self
                .identity
                .submit_project_agent(
                    access,
                    AgentCommand {
                        project,
                        action,
                        args,
                        mutation,
                    },
                    projects::guards_project_settings(method),
                    move |db| apply.run(db, hooks),
                )
                .await?;
            self.inline_project_receipt(access, audience, Some(project), receipt)
                .await
        })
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
