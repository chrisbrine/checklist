use super::{
    AgentAction, AgentCommand, IdentityService, Mutation, Subject, owner::check_agent_project,
    workflow::Preparation,
};
use crate::{
    Error,
    admission::{
        Access, Authorize, Caller, CommandId, CommandOutcome, OperationState, Receipt, ReceiptBody,
        ReceiptOutcome, Scope, Terminal, TransactionWork,
    },
    projects::ReadError,
    review,
};
use checklist_domain::identity::{Audience, Permission};
use checklist_objects::{
    uploads::CommitOutcome,
    versions::{Issuer, Objects},
};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::{sync::Arc, time::Duration};
use uuid::Uuid;

const METHOD: &str = "review_evidence_add";
const ACTION: AgentAction = AgentAction {
    method: METHOD,
    capability: METHOD,
    role: "reviewer",
    permission: Permission::Write,
};

impl IdentityService {
    /// Receipt and exact staging reservation commit before the inline worker
    /// sends bytes. An interrupted worker needs the original authenticated
    /// request again. The journal never includes the report or claim token.
    pub async fn write_review_report(
        &self,
        access: &str,
        project: &str,
        args: &Value,
        mutation: Mutation<'_>,
        objects: Arc<Objects>,
    ) -> Result<Receipt, ReadError> {
        let archives = self.prepare_source_archives(access, project, METHOD, args,
            Some(ACTION), Some(mutation.command_id.parse()?)).await;
        let result = self.write_review_report_with_archives(
            access, project, args, mutation, objects, &archives.verified,
        ).await;
        self.release_source_archives(archives).await;
        result
    }

    async fn write_review_report_with_archives(
        &self,
        access: &str,
        project: &str,
        args: &Value,
        mutation: Mutation<'_>,
        objects: Arc<Objects>,
        archives: &review::Archives,
    ) -> Result<Receipt, ReadError> {
        if mutation.signature.is_some() {
            return Err(Error::Unauthorized.into());
        }
        let (mut db, subject) = self.scoped_snapshot(access, Audience::Agent).await?;
        let grant_generation = super::owner::project_generation(&mut db, &subject, project).await?;
        db.commit().await?;
        let subject = Arc::new(subject);
        let preparation = Arc::new(Preparation::for_method(METHOD, project, args).with_archives(archives.clone()));
        let submit = Submission {
            preparation: preparation.clone(),
            subject: subject.clone(),
            args: args.clone(),
        };
        let receipt = self
            .submit_prepared_agent_boxed(
                access,
                AgentCommand {
                    project,
                    action: ACTION,
                    mutation,
                    args,
                },
                Some(&preparation),
                submit,
                |db, submission| Box::pin(submission.reserve(db)),
            )
            .await?;
        let ReceiptOutcome::Operation(operation) = &receipt.outcome else {
            return Ok(receipt);
        };
        if !matches!(
            operation.state,
            OperationState::Queued | OperationState::Running
        ) {
            return Ok(receipt);
        }
        let Some(mut lease) = self
            .store
            .claim_exact_operation_job(operation.id, METHOD)
            .await?
        else {
            return Ok(receipt);
        };
        let scope = Scope::Project {
            id: project,
            grant_generation,
        };
        let caller = subject.caller();
        let policy = RunningReport {
            identity: self,
            access,
            subject: &subject,
            project,
            args,
        };
        let run = self
            .store
            .start_resumable_operation(caller, scope, operation.id, &lease, &policy)
            .await?;
        let ReceiptBody::Inline(intent) = &run.intent else {
            return Err(Error::Conflict.into());
        };
        let report = review::report_input(args)?;
        let target = intent["task_id"].as_str().ok_or(Error::Conflict)?;
        if intent["size"].as_u64() != Some(report.bytes.len() as u64)
            || intent["sha256"].as_str() != Some(&report.digest.to_string())
        {
            return Err(Error::Conflict.into());
        }
        let command = receipt.command_id.parse::<CommandId>()?.as_uuid();
        let issuer = issuer(&subject);
        let binding = format!("review-report:{}", operation.id);
        let (upload, staged) = self.store.stage_running_operation(caller, scope, &run, &lease, &policy, async |db| {
            let prepared = review::prepare(db, project, METHOD, args).await.map_err(store_error)?
                .with_archives(archives.clone());
            let current = review::report_target(db, &prepared, args, &actor(&subject)).await.map_err(store_error)?;
            if current != target { return Err(Error::Conflict); }
            let previous: Option<Uuid> = sqlx::query_scalar("SELECT (details->>'upload_id')::uuid
                 FROM checklist.internal_receipts WHERE id=$1 AND family='review_report_upload' AND project_id=$2")
                .bind(&binding).bind(project).fetch_optional(&mut *db).await?;
            let upload = if let Some(upload) = previous { upload } else {
                let upload = objects.reserve_report(db, project, &issuer, current, report.bytes.len() as u64,
                    report.digest.to_string()).await.map_err(object_error)?;
                sqlx::query("INSERT INTO checklist.internal_receipts(id,project_id,family,revision,subject_id,created_at,details)
                    VALUES($1,$2,'review_report_upload',1,$3,clock_timestamp(),jsonb_build_object('upload_id',$4::uuid))")
                  .bind(&binding).bind(project).bind(operation.id.to_string()).bind(upload).execute(&mut *db).await?;
                upload
            };
            let staged = objects.prepare_report_stage(db, project, &issuer, upload, command).await.map_err(object_error)?;
            Ok((upload, staged))
        }).await?;
        let verified = if let Some(staged) = staged {
            match tokio::time::timeout(
                Duration::from_secs(12),
                objects.stage_report_bytes(staged, report.bytes),
            )
            .await
            {
                Ok(Ok(verified)) => Some(verified),
                _ => {
                    self.store.defer_job(&lease).await?;
                    return Ok(receipt);
                }
            }
        } else {
            None
        };
        self.store.renew_job(&mut lease).await?;
        let commit = self
            .store
            .stage_running_operation(caller, scope, &run, &lease, &policy, async |db| {
                objects
                    .claim_report_commit(db, project, &issuer, upload, command, verified.as_ref())
                    .await
                    .map_err(object_error)?;
                objects
                    .prepare_commit(db, project, &issuer, upload, command)
                    .await
                    .map_err(object_error)
            })
            .await?;
        let copy = tokio::time::timeout(Duration::from_secs(18), objects.copy(&commit)).await;
        let Ok(Ok(copy)) = copy else {
            self.store.defer_job(&lease).await?;
            return Ok(receipt);
        };
        self.store.renew_job(&mut lease).await?;
        self.store
            .finish_operation(caller, scope, &run, &lease, &policy, async |db| {
                let result = objects
                    .finish_commit(db, project, &issuer, copy)
                    .await
                    .map_err(object_error)?;
                if !matches!(result, CommitOutcome::Published(_)) {
                    return Err(Error::EffectRequiresReconciliation);
                }
                let prepared = review::prepare(db, project, METHOD, args)
                    .await
                    .map_err(store_error)?
                    .with_archives(archives.clone());
                let work =
                    review::attach_uploaded_report(db, &prepared, args, actor(&subject), upload)
                        .await;
                match work {
                    Ok(work) => Ok(TransactionWork {
                        outcome: Terminal::Success(ReceiptBody::Inline(work.outcome)),
                        events: work.events,
                        wake_jobs: work.wake_jobs,
                        protected_refcount: work.protected_refcount,
                    }),
                    Err(ReadError::Rule(code, details)) => {
                        Ok(TransactionWork::new(Terminal::Failure {
                            code: code.into(),
                            body: Some(ReceiptBody::Inline(details)),
                        }))
                    }
                    Err(error) => Err(store_error(error)),
                }
            })
            .await?;
        Ok(self
            .agent_receipt(access, project, ACTION, &receipt.command_id)
            .await?)
    }
}

struct Submission {
    preparation: Arc<Preparation>,
    subject: Arc<Subject>,
    args: Value,
}

impl Submission {
    async fn reserve(
        &self,
        db: &mut PgConnection,
    ) -> Result<TransactionWork<CommandOutcome>, Error> {
        let target = async {
            let prepared = self.preparation.take_review()?;
            review::report_target(db, &prepared, &self.args, &actor(&self.subject)).await
        }
        .await;
        let target = match target {
            Ok(target) => target,
            Err(ReadError::Rule(code, details)) => {
                return Ok(TransactionWork::new(CommandOutcome::Complete(
                    Terminal::Failure {
                        code: code.into(),
                        body: Some(ReceiptBody::Inline(details)),
                    },
                )));
            }
            Err(error) => return Err(store_error(error)),
        };
        let report = review::report_input(&self.args).map_err(store_error)?;
        Ok(TransactionWork::new(CommandOutcome::Queue {
            intent: ReceiptBody::Inline(
                json!({"task_id":target,"size":report.bytes.len(),"sha256":report.digest}),
            ),
        }))
    }
}

struct RunningReport<'a> {
    identity: &'a IdentityService,
    access: &'a str,
    subject: &'a Subject,
    project: &'a str,
    args: &'a Value,
}

impl Authorize for RunningReport<'_> {
    fn prepares_new(&self) -> bool {
        true
    }

    async fn prepare_new(&self, db: &mut PgConnection) -> Result<(), Error> {
        review::prepare(db, self.project, METHOD, self.args)
            .await
            .map_err(store_error)?;
        Ok(())
    }

    async fn authorize(
        &self,
        db: &mut PgConnection,
        _: Caller<'_>,
        scope: Scope<'_>,
        action: Access<'_>,
    ) -> Result<(), Error> {
        if action != (Access::RunOperation { method: METHOD }) {
            return Err(Error::Unauthorized);
        }
        let current = self
            .identity
            .check_access(db, self.access, Audience::Agent, self.subject.epoch)
            .await?;
        if current.id != self.subject.id || current.generation != self.subject.generation {
            return Err(Error::Unauthorized);
        }
        check_agent_project(db, &current, scope, ACTION).await
    }
}

fn issuer(subject: &Subject) -> Issuer<'_> {
    Issuer {
        id: &subject.id,
        owner: false,
        capability: METHOD,
        write: true,
    }
}

fn actor(subject: &Subject) -> crate::authority::Subject<'_> {
    crate::authority::Subject::Agent {
        session: &subject.id,
        principal: &subject.principal,
        generation: subject.generation,
    }
}

fn object_error(error: checklist_objects::versions::Error) -> Error {
    use checklist_objects::versions::Error as E;
    match error {
        E::Store(error) => error.into(),
        E::Forbidden => Error::Unauthorized,
        E::Missing => Error::NotFound,
        E::InvalidInput | E::TooLarge { .. } => Error::InvalidInput,
        E::Unavailable | E::Backend(_) | E::InFlight => Error::EffectRequiresReconciliation,
        _ => Error::Conflict,
    }
}

fn store_error(error: ReadError) -> Error {
    match error {
        ReadError::Auth(error) => error.into(),
        ReadError::Rule(..) => Error::Conflict,
    }
}
