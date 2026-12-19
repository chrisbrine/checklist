//! Core measurement runner capturing wire, PG stats, lock waits, allocator, and RSS per workflow.

use super::fixture::WorkloadFixture;
use super::memory::MemorySeparation;
use super::pg_stats::{LockWaitSample, LockWaitSampler, flush_workload_backend, observe_database};
use super::window::{ObservationSnapshot, WindowAttribution, attribute_window, utc_now_rfc3339};
use super::wire::WireSnapshot;
use crate::COUNTING_ALLOCATOR;
use std::future::Future;
use std::time::Instant;

#[derive(Clone, Debug)]
pub(crate) struct StepOutcome {
    pub(crate) useful_results: u64,
    pub(crate) empty_claims: u64,
    pub(crate) app_result_bytes: u64,
}

#[derive(Clone, Debug)]
pub(crate) struct WorkflowMeasurement {
    pub(crate) id: &'static str,
    pub(crate) category: &'static str,
    pub(crate) wall_ms: f64,
    pub(crate) wire: WireSnapshot,
    pub(crate) attribution: WindowAttribution,
    pub(crate) lock_waits: LockWaitSample,
    pub(crate) memory: MemorySeparation,
    pub(crate) outcome: StepOutcome,
    pub(crate) pg_stat_statements_unavailable: Option<&'static str>,
}

impl WorkflowMeasurement {
    pub(crate) fn buffer_reads(&self) -> u64 {
        self.attribution
            .db_delta
            .as_ref()
            .map_or(0, |d| d.buffer_reads())
    }

    pub(crate) fn temp_bytes(&self) -> u64 {
        self.attribution
            .db_delta
            .as_ref()
            .map_or(0, |d| d.temp_bytes)
    }

    pub(crate) fn temp_files(&self) -> u64 {
        self.attribution
            .db_delta
            .as_ref()
            .map_or(0, |d| d.temp_files)
    }

    pub(crate) fn buffer_reads_per_useful_result(&self) -> Option<f64> {
        (self.outcome.useful_results > 0)
            .then(|| self.buffer_reads() as f64 / self.outcome.useful_results as f64)
    }
}

pub(crate) async fn measure_workflow<F, Fut>(
    wf: &WorkloadFixture,
    id: &'static str,
    category: &'static str,
    body: F,
) -> WorkflowMeasurement
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = StepOutcome>,
{
    let start_pid = flush_workload_backend(&wf.f.pool, &wf.proxy).await;
    let mut ctrl = wf.control_pool.acquire().await.unwrap();
    let before = observe_database(&mut ctrl, &wf.db_name, start_pid, None).await;
    let start_snap = ObservationSnapshot {
        observed_at_utc: utc_now_rfc3339(),
        build: wf.build.clone(),
        resets: before.reset_boundaries,
        db: before.db_counters,
        statements: before.statements,
    };
    drop(ctrl);

    COUNTING_ALLOCATOR.reset_window();
    wf.proxy.metrics.reset();
    let sampler = LockWaitSampler::start(wf.control_pool.clone(), wf.db_name.clone());
    let started = Instant::now();
    let outcome = body().await;
    let wall_ms = started.elapsed().as_secs_f64() * 1000.0;
    let lock_waits = sampler.finish().await;
    let wire = wf.proxy.metrics.snapshot();
    let memory = MemorySeparation::capture(&COUNTING_ALLOCATOR);

    let end_pid = flush_workload_backend(&wf.f.pool, &wf.proxy).await;
    assert_eq!(
        start_pid, end_pid,
        "workload backend PID changed mid-window for {id}"
    );
    let mut ctrl = wf.control_pool.acquire().await.unwrap();
    let after = observe_database(&mut ctrl, &wf.db_name, end_pid, None).await;
    let end_snap = ObservationSnapshot {
        observed_at_utc: utc_now_rfc3339(),
        build: wf.build.clone(),
        resets: after.reset_boundaries,
        db: after.db_counters,
        statements: after.statements,
    };
    let attribution = attribute_window(&start_snap, &end_snap);
    WorkflowMeasurement {
        id,
        category,
        wall_ms,
        wire,
        attribution,
        lock_waits,
        memory,
        outcome,
        pg_stat_statements_unavailable: after.statements_unavailable,
    }
}
