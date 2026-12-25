//! Which job lanes a private worker turn may claim (CL-714). The worker wakes for its
//! own queues and claims only lanes with due work; housekeeping keeps its cadence.

use super::{BackupWorker, Error, Store};
use checklist_api_objects::object_retention::CLEAR_JOB;
use checklist_store_runtime::{
    backup_records::RETENTION_JOB_KIND, production::private_operation_lane, queues::LaneSpec,
};

pub(super) const BYTES_JOB: &str = "retention_bytes";

/// The job lanes of the private worker, in [`BackupLanes::specs`] order.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct BackupLanes {
    pub operations: bool,
    pub retention: bool,
    pub clear: bool,
    pub bytes: bool,
}

impl BackupLanes {
    pub const ALL: Self = Self {
        operations: true,
        retention: true,
        clear: true,
        bytes: true,
    };

    /// Private operations, automatic backup retention, scheduled object clears and
    /// exact retained bytes, in this order.
    pub fn specs() -> Vec<LaneSpec> {
        vec![
            private_operation_lane(),
            LaneSpec::kind(RETENTION_JOB_KIND),
            LaneSpec::kind(CLEAR_JOB),
            LaneSpec::kind(BYTES_JOB),
        ]
    }

    /// The lanes at these indices of [`Self::specs`].
    pub fn select(due: &[usize]) -> Self {
        let has = |index| due.contains(&index);
        Self {
            operations: has(0),
            retention: has(1),
            clear: has(2),
            bytes: has(3),
        }
    }
}

impl BackupWorker {
    /// One worker turn that claims only from the due lanes. Housekeeping runs on
    /// every turn as before. True when the turn did any work.
    pub fn turn_lanes<'a>(
        &'a mut self,
        store: &'a Store,
        due: BackupLanes,
    ) -> futures_util::future::LocalBoxFuture<'a, Result<bool, Error>> {
        Box::pin(self.run_turn_lanes(store, due))
    }

    async fn run_turn_lanes(&mut self, store: &Store, due: BackupLanes) -> Result<bool, Error> {
        self.periodic_cleanup(store).await?;
        if self.reconcile_exhausted_capture(store).await?
            || (due.retention && self.drain_retiring(store).await?)
        {
            return Ok(true);
        }
        let operation = match due.operations {
            true => store.claim_private_operation(self.owner).await?,
            false => None,
        };
        let Some(mut operation) = operation else {
            return self.idle_turn(store, due).await;
        };
        self.dispatch_operation(store, &mut operation).await?;
        Ok(true)
    }
}
