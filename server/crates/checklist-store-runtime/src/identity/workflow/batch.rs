use super::*;
use crate::admission::{OperationState, Scope};

struct BatchSubmission<'a> {
    identity: &'a IdentityService,
    access: &'a str,
    project: &'a str,
    subject: &'a Subject,
    preparation: &'a Preparation,
    grant_generation: i64,
}
impl IdentityService {
    pub(super) async fn submit_batch_verdict(
        &self,
        request: submission::WorkflowRequest<'_>,
        prep: Preparation,
        (subject, grant_generation): (&Subject, i64),
    ) -> Result<Receipt, ReadError> {
        let submission::WorkflowRequest { access, project, args, mutation, .. } = request;
        if mutation.signature.is_some() {
            return Err(Error::Unauthorized.into());
        }
        if subject.audience() != Audience::Agent {
            return Err(Error::Unauthorized.into());
        }
        let command_scope = Scope::Project { id: project, grant_generation };
        let command = AgentCommand { project, action: BATCH_VERDICT, mutation, args };
        let receipt = self
            .submit_prepared_agent_scoped_boxed((access, command), None, Some((subject, command_scope)), (), |_, _| {
                Box::pin(async {
                    Ok(TransactionWork::new(CommandOutcome::Queue {
                        intent: ReceiptBody::Inline(json!({"method":BATCH_VERDICT.method})),
                    }))
                })
            })
            .await?;
        BatchSubmission { identity: self, access, project, subject, preparation: &prep, grant_generation }
            .drive(receipt)
            .await
    }
}
impl BatchSubmission<'_> {
    async fn drive(&self, receipt: Receipt) -> Result<Receipt, ReadError> {
        let ReceiptOutcome::Operation(operation) = &receipt.outcome else {
            return Ok(receipt);
        };
        if !matches!(
            operation.state,
            OperationState::Queued | OperationState::Running
        ) {
            return Ok(receipt);
        }
        let Some(lease) = self
            .identity
            .store
            .claim_exact_operation_job(operation.id, BATCH_VERDICT.method)
            .await?
        else {
            return Ok(receipt);
        };
        // The validated request is the only copy carrying its claim tokens.
        // An exact admitted replay can provide them again for the same operation.
        let policy = BatchVerdict {
            identity: self.identity,
            access: self.access,
            subject: self.subject,
            preparation: self.preparation,
        };
        let scope = Scope::Project {
            id: self.project,
            grant_generation: self.grant_generation,
        };
        let caller = self.subject.caller();
        let run = self
            .identity
            .store
            .start_resumable_operation(caller, scope, operation.id, &lease, &policy)
            .await?;
        if !matches!(&run.intent, ReceiptBody::Inline(value) if value["method"] == BATCH_VERDICT.method)
        {
            return Err(Error::Conflict.into());
        }
        if let Err(error) = self
            .identity
            .store
            .finish_operation((caller, scope), &run, &lease, &policy, async |db| {
                self.apply(db).await
            })
            .await
            && !matches!(error, Error::Interrupted)
        {
            return Err(error.into());
        }
        Ok(self
            .identity
            .agent_receipt(
                self.access,
                self.project,
                BATCH_VERDICT,
                &receipt.command_id,
            )
            .await?)
    }
    async fn apply(&self, db: &mut PgConnection) -> Result<TransactionWork<Terminal>, Error> {
        let prepared = self.preparation.take()?;
        let verdict = match prepared {
            Ok(Prepared::Batch(batch)) => {
                batches::apply_with_context(
                    db,
                    &batch,
                    BATCH_VERDICT.method,
                    self.preparation.args(),
                    agent_subject(self.subject),
                    batches::Context {
                        files: &[],
                        store: Some(&self.identity.store),
                    },
                )
                .await
            }
            Ok(_) => return Err(Error::Conflict),
            Err(error) => Err(error),
        };
        match verdict {
            Ok(work) => Ok(TransactionWork {
                outcome: Terminal::Success(ReceiptBody::Inline(work.outcome)),
                events: work.events,
                wake_jobs: work.wake_jobs,
                protected_refcount: work.protected_refcount,
            }),
            Err(ReadError::Rule(code, details)) => Ok(TransactionWork::new(Terminal::Failure {
                code: code.into(),
                body: Some(ReceiptBody::Inline(details)),
            })),
            Err(ReadError::Auth(error)) => Err(error.into()),
        }
    }
}

const BATCH_VERDICT: AgentAction = AgentAction {
    method: "batch_review_record",
    capability: "batch_review_record",
    role: "reviewer",
    permission: Permission::Write,
};

struct BatchVerdict<'a> {
    identity: &'a IdentityService,
    access: &'a str,
    subject: &'a Subject,
    preparation: &'a Preparation,
}

impl crate::admission::Authorize for BatchVerdict<'_> {
    fn prepares_new(&self) -> bool {
        true
    }

    async fn prepare_new(&self, db: &mut PgConnection) -> Result<(), Error> {
        self.preparation.prepare(db).await
    }

    async fn authorize(
        &self,
        db: &mut PgConnection,
        _: crate::admission::Caller<'_>,
        scope: crate::admission::Scope<'_>,
        access: crate::admission::Access<'_>,
    ) -> Result<(), Error> {
        if access
            != (crate::admission::Access::RunOperation {
                method: BATCH_VERDICT.method,
            })
        {
            return Err(Error::Unauthorized);
        }
        let current = self
            .identity
            .check_access(
                db,
                self.access,
                Audience::Agent,
                self.subject.authority_epoch(),
            )
            .await?;
        if current.issuer_id() != self.subject.issuer_id()
            || current.generation() != self.subject.generation()
        {
            return Err(Error::Unauthorized);
        }
        crate::identity::owner::check_verified_agent_project(db, &current, scope, BATCH_VERDICT)
            .await
    }
}
