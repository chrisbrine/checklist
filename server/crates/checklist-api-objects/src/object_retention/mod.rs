//! Owner-only 4B registrar fragment and the shared worker terminal callbacks.

use checklist_domain::identity::{Audience, Digest, identifier_valid};
use checklist_object_operations::{
    portable_read::{PartRequest, PortableRead},
    versions::{Issuer, Objects},
};
use checklist_object_recovery::{
    backups::{ExportRequest, PreparedExport, VerifiedCapture},
    cleanup::{self, Apply, ClearSchedules, Filter, Page},
};
use checklist_store_admission::{
    CommandOutcome, Receipt, ReceiptBody, RemovalScope, Terminal, TransactionWork,
};
use checklist_store_core::{AuthError, Error};
use checklist_store_queues::{Job, enqueue_job};
use checklist_store_records::backup_records::VerifiedBackup;
use checklist_store_records_service::backup_records::publish_verified_backup;
use checklist_store_runtime::identity::{IdentityService, Mutation, OwnerCommand};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool};
use std::sync::Arc;
use uuid::Uuid;

pub const CLEAR_APPLY: &str = "clear_schedule_apply";
pub const BACKUP_EXPORT: &str = "backup_export";
pub const CLEAR_JOB: &str = "object_clear_schedule";
pub const OWNER_COMMANDS: &[&str] = &[CLEAR_APPLY, BACKUP_EXPORT];

#[derive(Debug)]
pub enum CreateError {
    Authentication(AuthError),
    Retention(cleanup::Error),
}

impl CreateError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Authentication(error) => error.code(),
            Self::Retention(error) => error.code(),
        }
    }

    pub fn details(&self) -> Option<Value> {
        matches!(self, Self::Retention(cleanup::Error::ScheduleLimit))
            .then(|| json!({"max_items":20000,"narrow_by":["ticket_id","kind","due_before"]}))
    }
}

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

    pub async fn create(
        &self,
        access: &str,
        project: &str,
        filter: &Filter,
        limit: Option<i32>,
    ) -> Result<Page, CreateError> {
        require_project(project).map_err(|error| CreateError::Authentication(error.into()))?;
        let (mut tx, subject) = self
            .identity
            .authenticate_transaction(access, Audience::Owner)
            .await
            .map_err(CreateError::Authentication)?;
        let page = self
            .schedules
            .create_on(
                &mut tx,
                &issuer(subject.issuer_id(), false),
                project,
                filter,
                limit,
            )
            .await
            .map_err(CreateError::Retention)?;
        tx.commit()
            .await
            .map_err(Error::from)
            .map_err(|error| CreateError::Authentication(error.into()))?;
        Ok(page)
    }

    pub async fn page(
        &self,
        access: &str,
        project: &str,
        cursor: &str,
        limit: Option<i32>,
    ) -> Result<Page, AuthError> {
        require_project(project)?;
        let (mut tx, subject) = self
            .identity
            .authenticate_transaction(access, Audience::Owner)
            .await?;
        let page = self
            .schedules
            .page_on(
                &mut tx,
                &issuer(subject.issuer_id(), false),
                project,
                cursor,
                limit,
            )
            .await
            .map_err(store_error)?;
        tx.commit().await.map_err(Error::from)?;
        Ok(page)
    }

    pub async fn result(
        &self,
        access: &str,
        project: &str,
        job: Uuid,
        ordinal: i64,
        limit: Option<i32>,
    ) -> Result<Value, AuthError> {
        require_project(project)?;
        let (mut tx, subject) = self
            .identity
            .authenticate_transaction(access, Audience::Owner)
            .await?;
        let result = cleanup::result_page(
            &mut tx,
            &issuer(subject.issuer_id(), false),
            project,
            job,
            ordinal,
            limit,
        )
        .await
        .map_err(store_error)?;
        tx.commit().await.map_err(Error::from)?;
        Ok(result)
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
        let subject = self.identity.authenticate(access, Audience::Owner).await?;
        let device = subject.issuer_id().to_owned();
        let owned = args.clone();
        let scoped = project.to_owned();
        self.identity
            .submit_owner(
                access,
                owner_command(CLEAR_APPLY, project, args, mutation),
                move |db, _owner| {
                    let (device, args, project) = (device.clone(), owned.clone(), scoped.clone());
                    Box::pin(async move { apply_schedule(db, &device, &project, &args).await })
                },
            )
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
        let args_owned = args.clone();
        let scoped = project.to_owned();
        self.identity
            .submit_owner(
                access,
                owner_command(BACKUP_EXPORT, project, args, mutation),
                move |db, owner| {
                    let (args, project, request) =
                        (args_owned.clone(), scoped.clone(), request.clone());
                    Box::pin(
                        async move { queue_export(db, &project, &request, args, &owner).await },
                    )
                },
            )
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
        require_project(project)?;
        let (mut tx, subject) = self
            .identity
            .authenticate_transaction(access, Audience::Owner)
            .await?;
        let part = self
            .objects
            .portable_read(
                &mut tx,
                &issuer(subject.issuer_id(), false),
                project,
                request,
            )
            .await
            .map_err(store_error)?;
        tx.commit().await.map_err(Error::from)?;
        Ok(part)
    }
}

async fn apply_schedule(
    db: &mut PgConnection,
    device: &str,
    project: &str,
    args: &Value,
) -> Result<TransactionWork<CommandOutcome>, Error> {
    let args: Apply = decode(args)?;
    let job = Uuid::new_v4();
    if let Err(error) = cleanup::apply(db, &issuer(device, true), project, &args, job).await {
        return domain_refusal(error);
    }
    let target = job.to_string();
    enqueue_job(
        db,
        &Job {
            kind: CLEAR_JOB,
            dedupe_key: &target,
            project_id: Some(project),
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
    project: &str,
    request: &ExportRequest,
    args: Value,
    owner: &checklist_store_runtime::identity::VerifiedOwner,
) -> Result<TransactionWork<CommandOutcome>, Error> {
    let Some(digest) =
        checklist_object_recovery::backups::projection_available(db, project, request)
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

pub async fn finish_capture(
    db: &mut PgConnection,
    operation: Uuid,
    verified: VerifiedCapture,
) -> Result<TransactionWork<Terminal>, Error> {
    let worker_project: Option<Option<String>> = sqlx::query_scalar(
        "SELECT o.project_id::text FROM checklist.operations o
         JOIN checklist.internal_receipts r ON r.id='operation-authority:'||o.id::text
            AND r.family='operation_authority'
         WHERE o.id=$1 AND r.details#>>'{identity,kind}'='agent_session'",
    )
    .bind(operation)
    .fetch_optional(&mut *db)
    .await?;
    if let Some(project) = worker_project {
        checklist_store_records::backup_records::require_worker_storage_policy(
            db,
            project.as_deref().ok_or(Error::Unauthorized)?,
        )
        .await?;
    }
    checklist_store_records::backup_records::lock(db).await?;
    let exact:bool=sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM checklist.backup_capture_barriers c
           JOIN checklist.objects m ON m.id=c.manifest_part JOIN checklist.objects d ON d.id=c.database_part
           WHERE c.backup_id=$1 AND c.state='capturing' AND c.manifest_part=$2 AND m.sha256=$3
             AND m.state='available' AND d.state='available' AND d.sha256=c.source_snapshot_digest
             AND (SELECT count(*) FROM checklist.backup_objects b WHERE b.backup_id=c.backup_id)=$4
             AND (SELECT count(*) FROM checklist.backup_capture_locators l WHERE l.backup_id=c.backup_id
                       AND l.released_at IS NULL)=$4)",
    ).bind(operation.to_string()).bind(verified.manifest_object).bind(verified.manifest_sha256.as_slice())
        .bind(verified.object_count).fetch_one(&mut *db).await?;
    if !exact {
        return Err(Error::RetentionUnproved);
    }
    let work = publish_verified_backup(
        db,
        operation,
        VerifiedBackup {
            manifest_object: verified.manifest_object,
            manifest_sha256: Digest::from_slice(&verified.manifest_sha256)?,
            object_count: verified.object_count,
            logical_bytes: verified.logical_bytes,
            captured_project_ids: verified.captured_project_ids,
        },
    )
    .await?;
    Ok(work)
}

pub async fn finish_export(
    db: &mut PgConnection,
    export: &PreparedExport,
) -> Result<TransactionWork<Terminal>, Error> {
    let receipt = export.publish(db).await.map_err(store_error)?;
    let data = serde_json::to_value(receipt).map_err(|_| Error::Conflict)?;
    Ok(TransactionWork::new(Terminal::Success(
        ReceiptBody::Inline(data),
    )))
}

fn require_project(project: &str) -> Result<(), Error> {
    if identifier_valid(project) {
        Ok(())
    } else {
        Err(Error::InvalidInput)
    }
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

fn owner_command<'a>(
    method: &'static str,
    project: &'a str,
    args: &'a Value,
    mutation: Mutation<'a>,
) -> OwnerCommand<'a> {
    OwnerCommand {
        method,
        project: Some(project),
        args,
        command_id: mutation.command_id,
        admission: mutation.admission,
        signature: mutation.signature,
        legacy_digest: None,
        removal_scope: RemovalScope::Project,
        removes_content: false,
    }
}

fn domain_refusal(error: cleanup::Error) -> Result<TransactionWork<CommandOutcome>, Error> {
    match error {
        cleanup::Error::Database(_) | cleanup::Error::Storage(_) => Err(store_error(error)),
        _ => Ok(TransactionWork::new(CommandOutcome::Complete(
            Terminal::Failure {
                code: error.code().into(),
                body: None,
            },
        ))),
    }
}

fn store_error(error: cleanup::Error) -> Error {
    match error {
        cleanup::Error::Database(error) => Error::from(error),
        cleanup::Error::Forbidden => Error::Unauthorized,
        cleanup::Error::Missing => Error::NotFound,
        cleanup::Error::CursorReset => Error::CursorReset,
        cleanup::Error::Unproved => Error::RetentionUnproved,
        _ => Error::Conflict,
    }
}

pub async fn finish_prune(
    db: &mut PgConnection,
    proof: checklist_object_recovery::backups::VerifiedRetirement,
) -> Result<(), Error> {
    let (generation, intent) = proof.into_binding();
    checklist_store_records::backup_records::finish_retirement(
        db,
        &checklist_store_records::backup_records::Retirement {
            backup_id: generation.to_string(),
            intent,
        },
    )
    .await
}
