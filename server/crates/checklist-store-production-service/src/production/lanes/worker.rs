//! The lanes of the production worker. Ordinary operations and round deletions
//! run together as before; the other due lanes run after them, in order.

use super::{LaneDriver, Outcome, Pass, Timing, Turn, private_operation_lane};
use crate::production::{
    CLOSED_EVIDENCE, OperationLane, OperationRunner, closed_evidence_turn, operation_lane_turn,
};
use checklist_store_admission::{AdmissionStore, queues::LaneSpec};
use checklist_store_core::{Error, Primary};
use sqlx::PgPool;
use uuid::Uuid;

pub const CONTEXT_NOTICE_KIND: &str = "project_context_notice";

/// The lanes of the production worker, in index order.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum JobLane {
    Operations,
    Deletions,
    ContextNotices,
    ClosedEvidence,
    TerminalMedia,
}

impl JobLane {
    pub const ALL: [Self; 5] = [
        Self::Operations,
        Self::Deletions,
        Self::ContextNotices,
        Self::ClosedEvidence,
        Self::TerminalMedia,
    ];

    /// Listen for the production worker's lanes on a dedicated connection of `pool`.
    pub fn driver(has_stages: bool, pool: PgPool) -> LaneDriver {
        let specs = Self::ALL.iter().map(|lane| lane.spec(has_stages)).collect();
        // The recovery worker runs private operations and staged transfers wait
        // for stages; a request drives any other open operation job.
        let elsewhere = vec![private_operation_lane(), OperationLane::Ordinary.spec(true)];
        LaneDriver::spawn(specs, pool, Timing::PRODUCTION).with_reclaim(elsewhere)
    }

    fn spec(self, has_stages: bool) -> LaneSpec {
        match self {
            Self::Operations => OperationLane::Ordinary.spec(has_stages),
            Self::Deletions => OperationLane::Deletion.spec(has_stages),
            Self::ContextNotices => LaneSpec::kind(CONTEXT_NOTICE_KIND),
            Self::ClosedEvidence => LaneSpec::kind(CLOSED_EVIDENCE),
            Self::TerminalMedia => {
                LaneSpec::kind(checklist_store_media_decisions::TERMINAL_JOB_KIND)
            }
        }
    }

    fn is_operation(self) -> bool {
        matches!(self, Self::Operations | Self::Deletions)
    }
}

/// The production worker turns that live above this crate.
pub trait WorkerTurns: OperationRunner {
    /// Run both operation lanes and one context notice, and settle orphaned
    /// request operations. True when any of them claimed a job.
    fn operation_turn(&self, owner: Uuid) -> impl Future<Output = Result<bool, Error>> + Send;
    fn context_notice_turn(&self, owner: Uuid) -> impl Future<Output = Result<bool, Error>> + Send;
    fn terminal_media_turn(&self, owner: Uuid) -> impl Future<Output = Result<bool, Error>> + Send;
}

/// One production worker process.
pub struct ProductionWorker<'a, T> {
    pub primary: &'a Primary,
    pub admission: &'a AdmissionStore,
    pub turns: &'a T,
    pub owner: Uuid,
    pub has_stages: bool,
}

impl<T: WorkerTurns> ProductionWorker<'_, T> {
    /// Run one pass: a sweep after the wake listener (re)subscribed, the due
    /// lanes, a reclaim or a horizon read. Returns the refusals to log.
    pub async fn pass(&self, lanes: &mut LaneDriver) -> Vec<Error> {
        match lanes.next() {
            Pass::Sweep => self.sweep(lanes).await,
            Pass::Lanes(due) => self.run(lanes, &due).await,
            Pass::Reclaim => {
                let result = self.admission.reclaim_request_operations().await;
                lanes.record_reclaim();
                result.err().into_iter().collect()
            }
            Pass::Probe => lanes
                .probe(self.admission)
                .await
                .err()
                .into_iter()
                .collect(),
            Pass::Idle => Vec::new(),
        }
    }

    async fn sweep(&self, lanes: &mut LaneDriver) -> Vec<Error> {
        let results = [
            self.turns.operation_turn(self.owner).await,
            self.turn(JobLane::ClosedEvidence).await,
            self.turn(JobLane::TerminalMedia).await,
        ];
        let outcome = match (
            results.iter().any(Result::is_err),
            results.iter().any(|result| matches!(result, Ok(true))),
        ) {
            (true, _) => Outcome::Failed,
            (false, true) => Outcome::Worked,
            (false, false) => Outcome::Empty,
        };
        lanes.record_turn(&Turn::All, outcome);
        results.into_iter().filter_map(Result::err).collect()
    }

    async fn run(&self, lanes: &mut LaneDriver, due: &[usize]) -> Vec<Error> {
        let lane = |index: usize| JobLane::ALL.get(index).copied();
        let (operations, others): (Vec<_>, Vec<_>) = due
            .iter()
            .filter_map(|&index| Some((index, lane(index)?)))
            .partition(|(_, lane)| lane.is_operation());
        let together = operations.iter().map(|&(_, lane)| self.turn(lane));
        let mut results = futures_util::future::join_all(together).await;
        for &(_, lane) in &others {
            results.push(self.turn(lane).await);
        }
        let ran = operations.into_iter().chain(others);
        ran.zip(results)
            .filter_map(|((index, _), result)| {
                lanes.record(index, Outcome::of(&result));
                result.err()
            })
            .collect()
    }

    async fn turn(&self, lane: JobLane) -> Result<bool, Error> {
        let (owner, admission) = (self.owner, self.admission);
        let operations = async |lane| {
            operation_lane_turn(admission, owner, lane, self.has_stages, self.turns).await
        };
        match lane {
            JobLane::Operations => operations(OperationLane::Ordinary).await,
            JobLane::Deletions => operations(OperationLane::Deletion).await,
            JobLane::ContextNotices => self.turns.context_notice_turn(owner).await,
            JobLane::ClosedEvidence => closed_evidence_turn(self.primary, admission, owner).await,
            JobLane::TerminalMedia => self.turns.terminal_media_turn(owner).await,
        }
    }
}
