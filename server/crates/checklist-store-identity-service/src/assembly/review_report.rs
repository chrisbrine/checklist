mod admission;
mod receipt;
mod worker;

use super::authorization::{AgentAction, agent_scope, check_agent_project, project_generation};
use super::workflow::Preparation;
use super::{ReadContext, caller};
use checklist_domain::identity::{Audience, Permission};
use checklist_object_operations::{
    uploads::{CommitOutcome, CopyResult},
    versions::{Issuer, Objects},
};
use checklist_store_admission::{
    Access, AdmissionStore, Authorize, Caller, Command, CommandDigest, CommandId, CommandOutcome,
    OperationState, Receipt, ReceiptBody, ReceiptOutcome, RemovalScope, Scope, Terminal,
    TransactionWork,
};
use checklist_store_core::{Error, Lane};
use checklist_store_identity::{
    CredentialIdentity, CredentialsStore,
    owner::{OwnerHeaders, validate_args},
};
use checklist_store_projects::ReadError;
use checklist_store_review_mutations::review;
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

pub struct ReportService<'a> {
    pub read: ReadContext<'a>,
    pub admission: &'a AdmissionStore,
}
pub struct ReportMutation<'a> {
    pub command_id: &'a str,
    pub admission: Option<&'a str>,
    pub signature: Option<&'a OwnerHeaders>,
}
pub struct ReportRequest<'a> {
    pub access: &'a str,
    pub project: &'a str,
    pub args: &'a Value,
    pub mutation: ReportMutation<'a>,
    pub objects: Arc<Objects>,
    pub archives: &'a review::Archives,
}
struct ReportCommand<'a> {
    access: &'a str,
    project: &'a str,
    args: &'a Value,
    mutation: ReportMutation<'a>,
}

struct ReportRun<'a> {
    access: &'a str,
    project: &'a str,
    args: &'a Value,
    objects: &'a Objects,
    archives: &'a review::Archives,
    subject: &'a CredentialIdentity,
    grant_generation: i64,
}

impl ReportService<'_> {
    pub async fn write(&self, request: ReportRequest<'_>) -> Result<Receipt, ReadError> {
        let ReportRequest {
            access,
            project,
            args,
            mutation,
            objects,
            archives,
        } = request;
        if mutation.signature.is_some() {
            return Err(Error::Unauthorized.into());
        }
        let (mut db, subject) = self.read.scoped_snapshot(access, Audience::Agent).await?;
        let grant_generation = project_generation(&mut db, &subject, project).await?;
        db.commit().await?;
        let subject = Arc::new(subject);
        let preparation = Arc::new(
            Preparation::for_method(METHOD, project, args).with_archives(archives.clone()),
        );
        let submit = Submission {
            preparation: preparation.clone(),
            subject: subject.clone(),
            args: args.clone(),
        };
        let receipt = self
            .reserve_command(
                &ReportCommand {
                    access,
                    project,
                    args,
                    mutation,
                },
                &preparation,
                submit,
            )
            .await?;
        let command_id = receipt.command_id.clone();
        let result = Box::pin(self.drive_report(
            ReportRun {
                access,
                project,
                args,
                objects: &objects,
                archives,
                subject: &subject,
                grant_generation,
            },
            receipt,
        ))
        .await;
        self.report_outcome(access, project, &command_id, result)
            .await
    }
}

struct ReportAttachment<'a> {
    objects: &'a Objects,
    project: &'a str,
    issuer: &'a Issuer<'a>,
    args: &'a Value,
    subject: &'a CredentialIdentity,
    archives: &'a review::Archives,
    upload: Uuid,
}

async fn finish_report_attachment(
    db: &mut PgConnection,
    input: ReportAttachment<'_>,
    copy: CopyResult<'_>,
) -> Result<TransactionWork<Terminal>, Error> {
    let ReportAttachment {
        objects,
        project,
        issuer,
        args,
        subject,
        archives,
        upload,
    } = input;
    let result = objects
        .finish_commit(db, project, issuer, copy)
        .await
        .map_err(object_error)?;
    if !matches!(result, CommitOutcome::Published(_)) {
        return Err(Error::EffectRequiresReconciliation);
    }
    let prepared = review::prepare(db, project, METHOD, args)
        .await
        .map_err(store_error)?
        .with_archives(archives.clone());
    let work = review::attach_uploaded_report(db, &prepared, args, actor(subject), upload).await;
    match work {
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
        Err(error) => Err(store_error(error)),
    }
}

struct Submission {
    preparation: Arc<Preparation>,
    subject: Arc<CredentialIdentity>,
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
                json!({"task_id":target,"size":report.bytes.len(),"sha256":report.digest,"measure_format":1}),
            ),
        }))
    }
}

struct RunningReport<'a> {
    credentials: &'a CredentialsStore,
    access: &'a str,
    subject: &'a CredentialIdentity,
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
            .credentials
            .check_access(db, self.access, Audience::Agent, self.subject.epoch)
            .await?;
        if current.id != self.subject.id || current.generation != self.subject.generation {
            return Err(Error::Unauthorized);
        }
        check_agent_project(db, &current, scope, ACTION).await
    }
}

fn issuer(subject: &CredentialIdentity) -> Issuer<'_> {
    Issuer {
        id: &subject.id,
        owner: false,
        capability: METHOD,
        write: true,
    }
}

fn actor(subject: &CredentialIdentity) -> checklist_store_authority::Subject<'_> {
    checklist_store_authority::Subject::Agent {
        session: &subject.id,
        principal: &subject.principal,
        generation: subject.generation,
    }
}

fn object_error(error: checklist_object_operations::versions::Error) -> Error {
    use checklist_object_operations::versions::Error as E;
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
