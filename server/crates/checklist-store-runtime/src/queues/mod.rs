//! Worker leases and delivery admission through the compatibility Store API.

pub use checklist_store_admission::queues::{
    FailureDisposition, Job, LaneSpec, Lease, OpenJobs, WorkerLane, enqueue_job,
};
pub(crate) use checklist_store_admission::queues::{finish_lease, lock_lease};

use crate::{Error, Store};
use uuid::Uuid;

impl Store {
    pub async fn claim_jobs(&self, lane: &WorkerLane<'_>, limit: u8) -> Result<Vec<Lease>, Error> {
        self.admission.claim_jobs(lane, limit).await
    }

    pub(crate) async fn claim_exact_operation_job(
        &self,
        operation: Uuid,
        method: &'static str,
    ) -> Result<Option<Lease>, Error> {
        self.admission
            .claim_exact_operation_job(operation, method)
            .await
    }

    pub async fn renew_job(&self, lease: &mut Lease) -> Result<(), Error> {
        self.admission.renew_job(lease).await
    }

    pub async fn complete_job(&self, lease: &Lease) -> Result<(), Error> {
        self.admission.complete_job(lease).await
    }

    pub async fn defer_job(&self, lease: &Lease) -> Result<(), Error> {
        self.admission.defer_job(lease).await
    }

    pub async fn fail_job(
        &self,
        lease: &Lease,
        code: &str,
        disposition: FailureDisposition,
    ) -> Result<(), Error> {
        self.admission.fail_job(lease, code, disposition).await
    }
}
