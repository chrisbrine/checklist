use super::*;
use checklist_store_identity_service::assembly::source_archives::SourceArchiveInput;

struct WorkflowRequest<'a> {
    access: &'a str,
    project: &'a str,
    method: &'static str,
    args: &'a Value,
    mutation: Mutation<'a>,
}
struct WorkflowScope {
    audience: Audience,
    action: AgentAction,
    grant: i64,
}
impl IdentityService {
    pub fn write_workflow<'a>(
        &'a self,
        access: &'a str,
        project: &'a str,
        method: &'static str,
        args: &'a Value,
        mutation: Mutation<'a>,
    ) -> futures_util::future::BoxFuture<'a, Result<Receipt, ReadError>> {
        Box::pin(self.run_workflow(WorkflowRequest {
            access,
            project,
            method,
            args,
            mutation,
        }))
    }

    async fn run_workflow(&self, request: WorkflowRequest<'_>) -> Result<Receipt, ReadError> {
        let WorkflowRequest {
            access,
            project,
            method,
            args,
            ref mutation,
        } = request;
        if workflow_method(method).is_none() {
            return Err(Error::NotFound.into());
        }
        let audience = crate::identity::assembly::audience(access)?;
        let prep = Preparation::for_method(method, project, args);
        let transient = Arc::new(Mutex::new(None));
        let (mut db, subject) = self.scoped_snapshot(access, audience).await?;
        let grant = crate::identity::owner::project_generation(&mut db, &subject, project).await?;
        let role = prep.role(&mut db).await?;
        let capability = prep.capability(&mut db).await?;
        db.commit().await?;
        let action = AgentAction {
            method,
            capability,
            role,
            permission: Permission::Write,
        };
        let source = self
            .prepare_source_archives(SourceArchiveInput {
                access,
                project,
                method,
                args,
                action: Some(action),
                command: Some(mutation.command_id.parse()?),
            })
            .await;
        let prep = prep.with_archives(source.verified.clone());
        let scope = WorkflowScope {
            audience,
            action,
            grant,
        };
        let result = self
            .submit_workflow(request, scope, prep, subject, transient)
            .await;
        self.release_source_archives(source).await;
        result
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
            return self
                .submit_batch_verdict(access, project, args, mutation, prep)
                .await;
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
        Ok(self
            .submit_prepared_agent_boxed(
                access,
                AgentCommand {
                    project,
                    action: scope.action,
                    mutation,
                    args,
                },
                Some(prep),
                run,
                |db, run| Box::pin(run.clone().apply(db, None)),
            )
            .await?)
    }
}
