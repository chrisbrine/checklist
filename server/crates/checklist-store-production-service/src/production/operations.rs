use checklist_store_admission::{
    AdmissionStore,
    queues::{FailureDisposition, Lease},
};
use checklist_store_core::Error;
use checklist_store_operations::routing::{DELETION, operation_methods};
use uuid::Uuid;
pub trait OperationRunner: Send + Sync {
    fn run_bound_operation(
        &self,
        lease: &mut Lease,
    ) -> impl Future<Output = Result<(), Error>> + Send;
}

pub async fn production_operation_turn(
    admission: &AdmissionStore,
    owner: Uuid,
    has_stages: bool,
    runner: &impl OperationRunner,
) -> Result<(), Error> {
    let methods = operation_methods(has_stages);
    let (ordinary, deletion, reclaimed) = tokio::join!(
        run_operation_jobs(admission, owner, &methods, 3, runner),
        run_operation_jobs(admission, owner, &[DELETION], 2, runner),
        // Only requests drive reports, batch verdicts and upload commits; settle
        // any whose driver stopped.
        admission.reclaim_request_operations(),
    );
    ordinary.and(deletion).and(reclaimed.map(drop))
}

async fn run_operation_jobs(
    admission: &AdmissionStore,
    owner: Uuid,
    methods: &[&str],
    limit: u8,
    runner: &impl OperationRunner,
) -> Result<(), Error> {
    let jobs = admission
        .claim_operation_jobs(owner, methods, limit)
        .await?;
    let results = futures_util::future::join_all(jobs.into_iter().map(|mut job| async move {
        admission.renew_job(&mut job).await?;
        if let Err(error) = runner.run_bound_operation(&mut job).await {
            if !matches!(error, Error::LeaseLost) {
                admission
                    .fail_job(&job, error.code(), FailureDisposition::SafeRetry)
                    .await?;
            }
            return Err(error);
        }
        Ok(())
    }))
    .await;
    results.into_iter().collect()
}
