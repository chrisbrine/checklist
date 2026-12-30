mod intent;
mod reservation;
use intent::{ReportIntent, report_args, report_intent};
use reservation::{UploadReservation, reserve_report_upload};

use super::*;
use checklist_object_operations::uploads::{
    Commit, ReportCommit, ReportReservation, ReportStage, VerifiedReportStage,
};
use checklist_object_recovery::cleanup::UploadQuotaCleanup;
use checklist_store_admission::{OperationRun, queues::Lease};
use checklist_store_core::AuthError;

struct ReportCopy<'a> {
    upload: Uuid,
    command: Uuid,
    verified: Option<&'a VerifiedReportStage>,
}
type StageFuture<'a, T> =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<T, Error>> + Send + 'a>>;

fn boxed<'a, T>(
    fut: impl std::future::Future<Output = Result<T, Error>> + Send + 'a,
) -> StageFuture<'a, T> {
    Box::pin(fut)
}

enum ReportProgress {
    Finished,
    Deferred,
}

enum StagedBytes {
    Verified(Option<VerifiedReportStage>),
    Deferred,
}

impl ReportService<'_> {
    pub(super) async fn drive_report(
        &self,
        input: ReportRun<'_>,
        receipt: Receipt,
    ) -> Result<Receipt, ReadError> {
        let ReceiptOutcome::Operation(operation) = &receipt.outcome else { return Ok(receipt); };
        if !matches!(operation.state, OperationState::Queued | OperationState::Running) {
            return Ok(receipt);
        }
        let Some(mut lease) = self.claim_report_job(operation.id).await? else {
            return Ok(receipt);
        };
        let (scope, caller, _, policy) = self.run_authority(&input);
        let run = self
            .admission
            .start_resumable_operation(caller, scope, operation.id, &lease, &policy)
            .await?;
        match self.drive_upload(&input, &run, &mut lease, operation.id, &receipt).await {
            Ok(ReportProgress::Deferred) => Ok(receipt),
            Ok(ReportProgress::Finished)
            | Err(ReadError::Auth(AuthError::Store(Error::Interrupted))) => {
                self.known_report_receipt(input.access, input.project, &receipt.command_id).await
            }
            Err(error) => Err(error),
        }
    }
    async fn drive_upload(
        &self,
        input: &ReportRun<'_>,
        run: &OperationRun,
        lease: &mut Lease,
        operation: Uuid,
        receipt: &Receipt,
    ) -> Result<ReportProgress, ReadError> {
        let args = report_args(run, input.args);
        let input = &ReportRun {
            args: &args,
            ..*input
        };
        let intent = report_intent(run, receipt, operation, input.args)?;
        let (upload, staged) = self
            .stage_report_upload(input, run, lease, operation, &intent)
            .await?;
        let verified = match stage_report_bytes(
            self.admission,
            input.objects,
            lease,
            staged,
            &intent.report.bytes,
        )
        .await?
        {
            StagedBytes::Verified(verified) => verified,
            StagedBytes::Deferred => return Ok(ReportProgress::Deferred),
        };
        self.admission.renew_job(lease).await?;
        let commit = self
            .claim_report_copy(
                input,
                run,
                lease,
                ReportCopy {
                    upload,
                    command: intent.command,
                    verified: verified.as_ref(),
                },
            )
            .await?;
        let copy = tokio::time::timeout(Duration::from_secs(18), input.objects.copy(&commit)).await;
        let Ok(Ok(copy)) = copy else {
            self.admission.defer_job(lease).await?;
            return Ok(ReportProgress::Deferred);
        };
        self.admission.renew_job(lease).await?;
        self.finish_report(input, run, lease, upload, copy).await?;
        Ok(ReportProgress::Finished)
    }
    async fn stage_report_upload(
        &self,
        input: &ReportRun<'_>,
        run: &OperationRun,
        lease: &Lease,
        operation: Uuid,
        intent: &ReportIntent<'_>,
    ) -> Result<(Uuid, Option<ReportStage>), ReadError> {
        let (scope, caller, issuer, policy) = self.run_authority(input);
        let cleanup = UploadQuotaCleanup::inspect(input.objects, input.project, &issuer)
            .await
            .map_err(object_error)?;
        self.admission
            .stage_running_operation((caller, scope), run, lease, &policy, async move |db| {
                boxed(stage_report_upload_tx(
                    db, input, &issuer, operation, intent, cleanup,
                ))
                .await
            })
            .await
            .map_err(ReadError::from)
    }
    async fn claim_report_copy(
        &self,
        input: &ReportRun<'_>,
        run: &OperationRun,
        lease: &Lease,
        copy: ReportCopy<'_>,
    ) -> Result<Commit, ReadError> {
        let (scope, caller, issuer, policy) = self.run_authority(input);
        self.admission
            .stage_running_operation((caller, scope), run, lease, &policy, async move |db| {
                boxed(claim_report_copy_tx(
                    db,
                    input.objects,
                    input.project,
                    &issuer,
                    copy,
                ))
                .await
            })
            .await
            .map_err(ReadError::from)
    }
    async fn finish_report(
        &self,
        input: &ReportRun<'_>,
        run: &OperationRun,
        lease: &Lease,
        upload: Uuid,
        copy: CopyResult<'_>,
    ) -> Result<(), ReadError> {
        let (scope, caller, issuer, policy) = self.run_authority(input);
        let att = ReportAttachment {
            objects: input.objects,
            project: input.project,
            issuer: &issuer,
            args: input.args,
            subject: input.subject,
            archives: input.archives,
            upload,
        };
        self.admission
            .finish_operation((caller, scope), run, lease, &policy, async move |db| {
                boxed(finish_report_attachment(db, att, copy)).await
            })
            .await?;
        Ok(())
    }
    fn run_authority<'a>(
        &'a self,
        input: &'a ReportRun<'a>,
    ) -> (Scope<'a>, Caller<'a>, Issuer<'a>, RunningReport<'a>) {
        (
            Scope::Project {
                id: input.project,
                grant_generation: input.grant_generation,
            },
            caller(input.subject),
            issuer(input.subject),
            RunningReport {
                credentials: self.read.credentials,
                access: input.access,
                subject: input.subject,
                project: input.project,
                args: input.args,
            },
        )
    }
}

async fn stage_report_upload_tx(
    db: &mut PgConnection,
    input: &ReportRun<'_>,
    issuer: &Issuer<'_>,
    operation: Uuid,
    intent: &ReportIntent<'_>,
    cleanup: Option<UploadQuotaCleanup>,
) -> Result<(Uuid, Option<ReportStage>), Error> {
    let prepared = review::prepare(db, input.project, METHOD, input.args)
        .await
        .map_err(store_error)?
        .with_archives(input.archives.clone());
    let current = review::report_target(db, &prepared, input.args, &actor(input.subject))
        .await
        .map_err(store_error)?;
    if current != intent.target {
        return Err(Error::Conflict);
    }
    let upload = reserve_report_upload(
        db,
        UploadReservation {
            objects: input.objects,
            project: input.project,
            issuer,
            binding: &intent.binding,
            operation,
            target: current,
            report: &intent.report,
        },
        cleanup,
    )
    .await?;
    let staged = input
        .objects
        .prepare_report_stage(db, input.project, issuer, upload, intent.command)
        .await
        .map_err(object_error)?;
    Ok((upload, staged))
}

async fn claim_report_copy_tx(
    db: &mut PgConnection,
    objects: &Objects,
    project: &str,
    issuer: &Issuer<'_>,
    copy: ReportCopy<'_>,
) -> Result<Commit, Error> {
    let ReportCopy {
        upload,
        command,
        verified,
    } = copy;
    objects
        .claim_report_commit(
            db,
            project,
            issuer,
            ReportCommit { upload, command },
            verified,
        )
        .await
        .map_err(object_error)?;
    objects
        .prepare_commit(db, project, issuer, upload, command)
        .await
        .map_err(object_error)
}

async fn stage_report_bytes(
    admission: &AdmissionStore,
    objects: &Objects,
    lease: &Lease,
    staged: Option<ReportStage>,
    bytes: &[u8],
) -> Result<StagedBytes, ReadError> {
    let Some(staged) = staged else {
        return Ok(StagedBytes::Verified(None));
    };
    let timeout = tokio::time::timeout(
        Duration::from_secs(12),
        objects.stage_report_bytes(staged, bytes),
    )
    .await;
    match timeout {
        Ok(Ok(verified)) => Ok(StagedBytes::Verified(Some(verified))),
        _ => {
            admission.defer_job(lease).await?;
            Ok(StagedBytes::Deferred)
        }
    }
}
