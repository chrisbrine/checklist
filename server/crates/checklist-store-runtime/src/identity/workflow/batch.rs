use super::*;
use crate::admission::{OperationState, Scope};

struct BatchSubmission<'a> {
    identity: &'a IdentityService,
    access: &'a str,
    project: &'a str,
    args: &'a Value,
    subject: &'a Subject,
    preparation: &'a Preparation,
    grant_generation: i64,
}
impl IdentityService {
    pub(super) async fn submit_batch_verdict(
        &self,
        access: &str,
        project: &str,
        args: &Value,
        mutation: Mutation<'_>,
        prep: Preparation,
    ) -> Result<Receipt, ReadError> {
        if mutation.signature.is_some() {
            return Err(Error::Unauthorized.into());
        }
        let (mut db, subject) = self.scoped_snapshot(access, Audience::Agent).await?;
        let grant_generation =
            crate::identity::owner::project_generation(&mut db, &subject, project).await?;
        db.commit().await?;
        let receipt = self
            .submit_agent_boxed(
                access,
                AgentCommand {
                    project,
                    action: BATCH_VERDICT,
                    mutation,
                    args,
                },
                (),
                |_, _| {
                    Box::pin(async {
                        Ok(TransactionWork::new(CommandOutcome::Queue {
                            intent: ReceiptBody::Inline(json!({"method":BATCH_VERDICT.method})),
                        }))
                    })
                },
            )
            .await?;
        BatchSubmission {
            identity: self,
            access,
            project,
            args,
            subject: &subject,
            preparation: &prep,
            grant_generation,
        }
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
        self.identity
            .store
            .finish_operation((caller, scope), &run, &lease, &policy, async |db| {
                self.apply(db).await
            })
            .await?;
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
                    self.args,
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
        crate::identity::owner::check_agent_project(db, &current, scope, BATCH_VERDICT).await
    }
}
