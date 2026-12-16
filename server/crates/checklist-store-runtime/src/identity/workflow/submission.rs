use super::*;
use checklist_domain::identity::Origin;
use checklist_store_identity_service::assembly::{file_scopes, source_archives::SourceArchiveInput};

pub(super) struct WorkflowRequest<'a> {
    pub(super) access: &'a str,
    pub(super) project: &'a str,
    pub(super) method: &'static str,
    pub(super) args: &'a Value,
    pub(super) mutation: Mutation<'a>,
}

struct WorkflowScope {
    audience: Audience,
    action: AgentAction,
    grant: i64,
}
impl IdentityService {
    pub async fn write_workflow<'a>(
        &'a self,
        access: &'a str,
        project: &'a str,
        method: &'static str,
        args: &'a Value,
        (mutation, files): (Mutation<'a>, Option<(&'a Origin, &'a Value)>),
    ) -> Result<Receipt, ReadError> {
        if workflow_method(method).is_none() {
            return Err(Error::NotFound.into());
        }
        let audience = crate::identity::assembly::audience(access)?;
        let transient = Arc::new(Mutex::new(None));
        let (mut db, subject) = self.scoped_snapshot(access, audience).await?;
        let grant = crate::identity::owner::project_generation(&mut db, &subject, project).await?;
        let (resolved_args, prep) = checklist_store_identity_service::assembly::keys::prepare_workflow_args(
            &mut db, project, method, args,
        ).await?;
        let scopes = file_scopes::verify_if_present(
            &mut db, &crate::identity::owner::credential_identity(&subject), (project, method, args),
            (mutation.command_id, mutation.admission), files,
        ).await?;
        let prep = prep.with_file_scopes(scopes);
        let role = prep.role(&mut db).await?;
        let capability = prep.capability(&mut db).await?;
        db.commit().await?;
        let action = AgentAction {
            method,
            capability,
            role,
            permission: Permission::Write,
        };
        let action = self
            .finding_action(access, project, audience, action)
            .await?;
        let source = self.prepare_resolved_archives((access, project, method), resolved_args.as_ref(), action, mutation.command_id).await?;
        let prep = prep.with_archives(source.verified.clone());
        let scope = WorkflowScope {
            audience,
            action,
            grant,
        };
        let request = WorkflowRequest { access, project, method, args, mutation };
        let result = self
            .submit_workflow(request, scope, prep, subject, transient)
            .await;
        self.release_source_archives(source).await;
        result
    }

    async fn prepare_resolved_archives(
        &self, (access, project, method): (&str, &str, &'static str),
        resolved: Option<&Value>, action: AgentAction, command_id: &str,
    ) -> Result<crate::identity::source_archives::SourceArchives, ReadError> {
        let Some(args) = resolved else { return Ok(Default::default()); };
        Ok(self.prepare_source_archives(SourceArchiveInput {
            access, project, method, args, action: Some(action), command: Some(command_id.parse()?),
        }).await)
    }

    async fn finding_action(
        &self,
        access: &str,
        project: &str,
        audience: Audience,
        action: AgentAction,
    ) -> Result<AgentAction, AuthError> {
        if audience == Audience::Owner {
            return Ok(action);
        }
        let candidates = finding_actions(action);
        if candidates.len() == 1 {
            return Ok(action);
        }
        self.agent_project_action(access, project, &candidates)
            .await
    }

    async fn submit_workflow(
        &self,
        request: WorkflowRequest<'_>,
        scope: WorkflowScope,
        prep: Preparation,
        subject: Subject,
        transient: Arc<Mutex<Option<Value>>>,
    ) -> Result<Receipt, ReadError> {
        let WorkflowRequest {
            access,
            project,
            method,
            args,
            mutation,
        } = request;
        if method == "batch_review_record" {
            let request = WorkflowRequest { access, project, method, args, mutation };
            return self.submit_batch_verdict(request, prep, (&subject, scope.grant)).await;
        }
        let prep = Arc::new(prep);
        let subject = Arc::new(subject);
        let run = Execution {
            prep: prep.clone(),
            subject: subject.clone(),
            store: self.store.clone(),
            key_version: self.key_version,
            command_id: mutation.command_id.into(),
            grant: scope.grant,
            transient: transient.clone(),
        };
        let request = WorkflowRequest {
            access,
            project,
            method,
            args,
            mutation,
        };
        let mut receipt = self.admit_workflow(request, &scope, &prep, run).await?;
        if let ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(value))) =
            &mut receipt.outcome
        {
            project_workflow_claim(
                ClaimProjection {
                    identity: self,
                    access,
                    project,
                    method,
                    audience: scope.audience,
                    subject: &subject,
                    role: scope.action.role,
                    grant: scope.grant,
                    transient: &transient,
                },
                value,
            )
            .await
            .map_err(|error| receipt_projection_error(&receipt.command_id, error))?;
        }
        Ok(receipt)
    }

    async fn admit_workflow(
        &self,
        request: WorkflowRequest<'_>,
        scope: &WorkflowScope,
        prep: &Arc<Preparation>,
        run: Execution,
    ) -> Result<Receipt, ReadError> {
        let WorkflowRequest {
            access,
            project,
            method,
            args,
            mutation,
        } = request;
        if scope.audience == Audience::Owner {
            if !(OWNER_AUTHORITY.contains(&method)
                || OWNER_REVIEW.contains(&method)
                || TRIAGE.contains(&method))
            {
                return Err(Error::Unauthorized.into());
            }
            return Ok(self
                .submit_owner_with_preparation(
                    access,
                    OwnerCommand {
                        method,
                        project: Some(project),
                        command_id: mutation.command_id,
                        admission: mutation.admission,
                        signature: mutation.signature,
                        args,
                        legacy_digest: None,
                        removal_scope: RemovalScope::Project,
                        removes_content: false,
                    },
                    Some(crate::identity::owner::Preparation::Workflow(prep)),
                    move |db, proof| Box::pin(run.clone().apply(db, Some(proof))),
                )
                .await?);
        }
        if mutation.signature.is_some() {
            return Err(Error::InvalidInput.into());
        }
        let subject = run.subject.clone();
        let command_scope = crate::admission::Scope::Project { id: project, grant_generation: scope.grant };
        let command = AgentCommand { project, action: scope.action, mutation, args };
        Ok(self
            .submit_prepared_agent_scoped_boxed((access, command), Some(prep), Some((&subject, command_scope)), run, |db, run| {
                Box::pin(run.clone().apply(db, None))
            })
            .await?)
    }
}

fn finding_actions(worker: AgentAction) -> Vec<AgentAction> {
    let mut actions = vec![worker];
    if matches!(worker.method, "finding_severity_set" | "finding_waive") {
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
    fn finding_admission_keeps_worker_first_and_exact_reviewer_write_action() {
        for method in ["finding_severity_set", "finding_waive"] {
            let actions = finding_actions(AgentAction {
                method,
                capability: method,
                role: "worker",
                permission: Permission::Write,
            });
            assert_eq!(
                actions.iter().map(|a| a.role).collect::<Vec<_>>(),
                ["worker", "reviewer"]
            );
            for action in actions {
                assert_eq!(action.method, method);
                assert_eq!(action.capability, method);
                assert!(action.permission == Permission::Write);
            }
        }
    }

    #[test]
    fn finding_admission_does_not_change_phase_selected_roles() {
        for (method, role) in [
            ("work_claim", "worker"),
            ("work_claim", "reviewer"),
            ("review_record", "reviewer"),
            ("batch_release", "reviewer"),
            ("triage_orchestrate", "orchestrator"),
            ("work_submit", "worker"),
        ] {
            let actions = finding_actions(AgentAction {
                method,
                capability: method,
                role,
                permission: Permission::Write,
            });
            assert_eq!(actions.len(), 1);
            assert_eq!(actions[0].role, role);
        }
    }
}
