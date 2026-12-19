//! Wake job workers for their own queues and lease deadlines (CL-714).
//!
//! A committed ready job notifies its kind on one channel. Each worker listens on a
//! dedicated connection, wakes only the lanes of that kind and claims them until they
//! are drained. Then it reads, without a write, when its lanes next fall due (a retry,
//! a deferred job or another worker's lease) and sleeps until then. The read repeats on
//! an adaptive fallback that recovers lost notifications and blocked jobs; a
//! (re)subscribed listener triggers a sweep of every lane. The durable rows stay the
//! only authority: a wake only decides when a worker looks.

mod driver;
mod listener;
mod schedule;
#[cfg(test)]
mod tests;
mod worker;

pub use driver::{LaneDriver, Turn};
pub use schedule::{Outcome, Timing};
pub use worker::{CONTEXT_NOTICE_KIND, JobLane, ProductionWorker, WorkerTurns};

use driver::Pass;
use listener::JobWakes;
use schedule::Schedule;

use checklist_store_admission::{
    AdmissionStore,
    queues::{LaneSpec, OpenJobs},
};
use checklist_store_core::Error;
use checklist_store_operations::routing::PRIVATE_METHODS;

/// Reads when open jobs can next be claimed.
pub trait Horizon {
    fn open_jobs(
        &self,
        kinds: &[&str],
    ) -> impl Future<Output = Result<Vec<OpenJobs>, Error>> + Send;
}

impl Horizon for AdmissionStore {
    fn open_jobs(
        &self,
        kinds: &[&str],
    ) -> impl Future<Output = Result<Vec<OpenJobs>, Error>> + Send {
        AdmissionStore::open_jobs(self, kinds)
    }
}

/// The private operation lane of the recovery worker.
pub fn private_operation_lane() -> LaneSpec {
    LaneSpec::operations(PRIVATE_METHODS.to_vec())
}
