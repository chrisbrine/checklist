use checklist_store_admission::{
    AdmissionStore,
    queues::{FailureDisposition, LaneSpec, Lease},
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

/// The two operation lanes of the production worker. Deletions keep their own
/// lane so a slow round deletion never holds back ordinary operations.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OperationLane {
    Ordinary,
    Deletion,
}

impl OperationLane {
    pub fn spec(self, has_stages: bool) -> LaneSpec {
        LaneSpec::operations(self.methods(has_stages))
    }

    fn methods(self, has_stages: bool) -> Vec<&'static str> {
        match self {
            Self::Ordinary => operation_methods(has_stages),
            Self::Deletion => vec![DELETION],
        }
    }

    fn limit(self) -> u8 {
        match self {
            Self::Ordinary => 3,
            Self::Deletion => 2,
        }
    }
}

/// Run both operation lanes once and settle request operations whose driver
/// stopped. True when either lane claimed a job.
pub async fn production_operation_turn(
    admission: &AdmissionStore,
    owner: Uuid,
    has_stages: bool,
    runner: &impl OperationRunner,
) -> Result<bool, Error> {
    let lane = |lane| operation_lane_turn(admission, owner, lane, has_stages, runner);
    let (ordinary, deletion, reclaimed) = tokio::join!(
        lane(OperationLane::Ordinary),
        lane(OperationLane::Deletion),
        // Only requests drive reports, batch verdicts and upload commits; settle
        // any whose driver stopped.
        admission.reclaim_request_operations(),
    );
    let worked = ordinary? | deletion?;
    reclaimed?;
    Ok(worked)
}

/// Claim and run the due jobs of one operation lane. True when it claimed any.
pub async fn operation_lane_turn(
    admission: &AdmissionStore,
    owner: Uuid,
    lane: OperationLane,
    has_stages: bool,
    runner: &impl OperationRunner,
) -> Result<bool, Error> {
    let jobs = admission
        .claim_operation_jobs(owner, &lane.methods(has_stages), lane.limit())
        .await?;
    let worked = !jobs.is_empty();
    let results = futures_util::future::join_all(
        jobs.into_iter()
            .map(|job| run_one_operation(admission, lane, runner, job)),
    )
    .await;
    if lane == OperationLane::Deletion && results.iter().any(Result::is_err) {
        admission.settle_failed_operations(DELETION).await?;
    }
    results.into_iter().collect::<Result<(), Error>>()?;
    Ok(worked)
}

async fn run_one_operation(
    admission: &AdmissionStore,
    lane: OperationLane,
    runner: &impl OperationRunner,
    mut job: Lease,
) -> Result<(), Error> {
    admission.renew_job(&mut job).await?;
    let Err(error) = runner.run_bound_operation(&mut job).await else {
        return Ok(());
    };
    // An ordinary run overtaken by a removal was already queued again to reread;
    // keep the lane healthy so it drains immediately without a refusal warning.
    if lane == OperationLane::Ordinary && matches!(error, Error::Interrupted) {
        return Ok(());
    }
    // An interrupted deletion or lost lease has already ended or changed its job.
    if !matches!(error, Error::LeaseLost | Error::Interrupted) {
        admission
            .fail_job(&job, error.code(), FailureDisposition::SafeRetry)
            .await?;
    }
    Err(error)
}
