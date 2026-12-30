//! Owner-only 4B registrar fragment and the shared worker terminal callbacks.

use crate::terminal::store_error;
use checklist_domain::identity::{Audience, identifier_valid};
use checklist_object_operations::{
    portable_read::{PartRequest, PortableRead},
    versions::{Issuer, Objects},
};
use checklist_object_recovery::{
    backups::ExportRequest,
    cleanup::{self, Apply, ClearSchedules, Filter, Page},
};
use checklist_store_admission::{CommandOutcome, Receipt, ReceiptBody, Terminal, TransactionWork};
use checklist_store_core::{
    AuthError, Error,
    queues::{Job, enqueue_job},
};
use checklist_store_runtime::identity::{IdentityService, Mutation};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool};
use std::sync::Arc;
use uuid::Uuid;

mod errors;
pub use errors::CreateError;

pub const CLEAR_APPLY: &str = "clear_schedule_apply";
pub const BACKUP_EXPORT: &str = "backup_export";
pub const CLEAR_JOB: &str = "object_clear_schedule";
pub const OWNER_COMMANDS: &[&str] = &[CLEAR_APPLY, BACKUP_EXPORT];

pub struct Routes {
    identity: Arc<IdentityService>,
    schedules: ClearSchedules,
    objects: Arc<Objects>,
}

impl Routes {
    pub fn new(
        identity: Arc<IdentityService>,
        pool: PgPool,
        incarnation: Uuid,
        cursor_key: &[u8; 32],
        objects: Arc<Objects>,
    ) -> Self {
        Self {
            identity,
            schedules: ClearSchedules::new(pool.clone(), incarnation, cursor_key),
            objects,
        }
    }

    async fn owner_tx<T, F>(&self, access: &str, project: &str, f: F) -> Result<T, AuthError>
    where
        F: AsyncFnOnce(&mut PgConnection, Issuer<'_>) -> Result<T, cleanup::Error>,
    {
        require_project(project)?;
        let (mut tx, subject) = self
            .identity
            .authenticate_transaction(access, Audience::Owner)
            .await?;
        let out = f(&mut tx, issuer(subject.issuer_id(), false))
            .await
            .map_err(store_error)?;
        tx.commit().await.map_err(Error::from)?;
        Ok(out)
    }

    pub async fn create(
        &self,
        access: &str,
        project: &str,
        filter: &Filter,
        limit: Option<i32>,
    ) -> Result<Page, CreateError> {
        require_project(project).map_err(|e| CreateError::Authentication(e.into()))?;
        let (mut tx, subject) = self
            .identity
            .authenticate_transaction(access, Audience::Owner)
            .await
            .map_err(CreateError::Authentication)?;
        let owner = issuer(subject.issuer_id(), false);
        let resolved = errors::authorize_and_resolve(&mut tx, &owner, project, filter).await?;
        let page = self
            .schedules
            .create_on(&mut tx, &owner, project, &resolved, limit)
            .await
            .map_err(CreateError::Retention)?;
        tx.commit()
            .await
            .map_err(|e| CreateError::Authentication(Error::from(e).into()))?;
        Ok(page)
    }

    pub async fn page(
        &self,
        access: &str,
        project: &str,
        cursor: &str,
        limit: Option<i32>,
    ) -> Result<Page, AuthError> {
        self.owner_tx(access, project, async |db, owner| {
            self.schedules
                .page_on(db, &owner, project, cursor, limit)
                .await
        })
        .await
    }

    pub async fn result(
        &self,
        access: &str,
        project: &str,
        job: Uuid,
        ordinal: i64,
        limit: Option<i32>,
    ) -> Result<Value, AuthError> {
        self.owner_tx(access, project, async |db, owner| {
            cleanup::result_page(db, &owner, project, job, ordinal, limit).await
        })
        .await
    }

    pub async fn apply(
        &self,
        access: &str,
        project: &str,
        args: &Value,
        mutation: Mutation<'_>,
    ) -> Result<Receipt, AuthError> {
        require_project(project)?;
        let _: Apply = decode(args)?;
        let device = self
            .identity
            .authenticate(access, Audience::Owner)
            .await?
            .issuer_id()
            .to_owned();
        let (owned, scoped) = (args.clone(), project.to_owned());
        let mut cmd = mutation.owner_command(CLEAR_APPLY, args);
        cmd.project = Some(project);
        self.identity
            .submit_owner(access, cmd, move |db, _| {
                Box::pin(apply_schedule(
                    db,
                    device.clone(),
                    scoped.clone(),
                    owned.clone(),
                ))
            })
            .await
    }

    pub async fn export(
        &self,
        access: &str,
        project: &str,
        args: &Value,
        mutation: Mutation<'_>,
    ) -> Result<Receipt, AuthError> {
        require_project(project)?;
        let request: ExportRequest = decode(args)?;
        if !request.supported() {
            return Err(Error::InvalidInput.into());
        }
        let (args_owned, scoped) = (args.clone(), project.to_owned());
        let mut cmd = mutation.owner_command(BACKUP_EXPORT, args);
        cmd.project = Some(project);
        self.identity
            .submit_owner(access, cmd, move |db, owner| {
                Box::pin(queue_export(
                    db,
                    scoped.clone(),
                    request.clone(),
                    args_owned.clone(),
                    owner,
                ))
            })
            .await
    }

    /// Every mint and retry checks the signed export's exact membership and
    /// live scope. Return the transient handle only after the grant commits.
    pub async fn part(
        &self,
        access: &str,
        project: &str,
        request: &PartRequest,
    ) -> Result<PortableRead, AuthError> {
        self.owner_tx(access, project, async |db, owner| {
            self.objects
                .portable_read(db, &owner, project, request)
                .await
        })
        .await
    }
}

async fn apply_schedule(
    db: &mut PgConnection,
    device: String,
    project: String,
    args: Value,
) -> Result<TransactionWork<CommandOutcome>, Error> {
    let args: Apply = decode(&args)?;
    let job = Uuid::new_v4();
    if let Err(error) = cleanup::apply(db, &issuer(&device, true), &project, &args, job).await {
        return domain_refusal(error);
    }
    let target = job.to_string();
    enqueue_job(
        db,
        &Job {
            kind: CLEAR_JOB,
            dedupe_key: &target,
            project_id: Some(&project),
            machine_id: None,
            target_id: &target,
            target_generation: None,
        },
    )
    .await?;
    let mut work = TransactionWork::new(CommandOutcome::Complete(Terminal::Success(
        ReceiptBody::Inline(json!({"schedule_id":args.schedule_id,"job_id":job,"status":"queued"})),
    )));
    work.wake_jobs = true;
    Ok(work)
}

async fn queue_export(
    db: &mut PgConnection,
    project: String,
    request: ExportRequest,
    args: Value,
    owner: checklist_store_runtime::identity::VerifiedOwner,
) -> Result<TransactionWork<CommandOutcome>, Error> {
    let Some(digest) =
        checklist_object_recovery::backups::projection_available(db, &project, &request)
            .await
            .map_err(store_error)?
    else {
        return Ok(TransactionWork::new(CommandOutcome::Complete(
            Terminal::Failure {
                code: "PORTABLE_PROJECTION_REQUIRED".into(),
                body: None,
            },
        )));
    };
    Ok(TransactionWork::new(CommandOutcome::Queue {
        intent: ReceiptBody::Inline(json!({
            "method":BACKUP_EXPORT,"args":args,"owner_proof_id":owner.proof_id(),"projection_sha256":digest,
        })),
    }))
}

fn require_project(project: &str) -> Result<(), Error> {
    identifier_valid(project)
        .then_some(())
        .ok_or(Error::InvalidInput)
}

fn decode<T: for<'de> Deserialize<'de>>(args: &Value) -> Result<T, Error> {
    serde_json::from_value(args.clone()).map_err(|_| Error::InvalidInput)
}

fn issuer(id: &str, write: bool) -> Issuer<'_> {
    Issuer {
        id,
        owner: true,
        capability: CLEAR_APPLY,
        write,
    }
}

fn domain_refusal(error: cleanup::Error) -> Result<TransactionWork<CommandOutcome>, Error> {
    match error {
        cleanup::Error::Database(_) | cleanup::Error::Storage(_) => {
            Err(crate::terminal::store_error(error))
        }
        _ => Ok(TransactionWork::new(CommandOutcome::Complete(
            Terminal::Failure {
                code: error.code().into(),
                body: None,
            },
        ))),
    }
}
