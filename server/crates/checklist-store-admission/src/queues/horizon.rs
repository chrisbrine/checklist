//! Where worker lanes wait: the routed wake channel and the next due job of each lane.

use crate::AdmissionStore;
use crate::base::{Error, Lane};
use std::time::Duration;

/// Committed ready writes of a worker job notify this channel with the job kind.
pub const JOB_READY_CHANNEL: &str = "checklist_job_ready";

/// One worker lane: a job kind and, for operation jobs, the methods the lane runs.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LaneSpec {
    pub kind: &'static str,
    pub methods: Option<Vec<&'static str>>,
}

impl LaneSpec {
    pub fn kind(kind: &'static str) -> Self {
        Self {
            kind,
            methods: None,
        }
    }

    pub fn operations(methods: Vec<&'static str>) -> Self {
        Self {
            kind: "operation",
            methods: Some(methods),
        }
    }

    /// Whether this lane claims the open jobs of `kind` and operation `method`.
    pub fn runs(&self, kind: &str, method: Option<&str>) -> bool {
        self.kind == kind
            && self
                .methods
                .as_ref()
                .is_none_or(|methods| method.is_some_and(|method| methods.contains(&method)))
    }
}

/// The earliest claim time of the open jobs that share one kind and method.
#[derive(Clone, Debug)]
pub struct OpenJobs {
    pub kind: String,
    pub method: Option<String>,
    pub wait: Duration,
}

impl AdmissionStore {
    /// Read when the open jobs of these kinds can next be claimed. A worker
    /// claims, in a write transaction, only a lane whose wait has passed. Jobs
    /// parked at `available_at = 'infinity'` (a media deletion waiting for an
    /// import) have no due time: only the write that unparks them, which
    /// notifies the routed channel, makes them claimable.
    pub async fn open_jobs(&self, kinds: &[&str]) -> Result<Vec<OpenJobs>, Error> {
        let (mut tx, _) = self.begin(Lane::Read).await?;
        let rows: Vec<(String, Option<String>, f64)> = sqlx::query_as(include_str!("horizon.sql"))
            .bind(kinds)
            .fetch_all(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(rows
            .into_iter()
            .filter_map(|(kind, method, wait)| {
                let wait = Duration::try_from_secs_f64(wait).ok()?;
                Some(OpenJobs { kind, method, wait })
            })
            .collect())
    }
}
