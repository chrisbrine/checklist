//! Monitoring overhead benchmark: direct uninstrumented vs fully instrumented runs.

use super::budgets::verify_report_sanitized;
use super::fixture::WorkloadFixture;
use super::fixture_seed::QUEUE_EMPTY_KIND;
use super::runner::{StepOutcome, measure_workflow};
use crate::COUNTING_ALLOCATOR;
use crate::identity_fixture::{PROJECT, service as direct_identity_service};
use checklist_store_admission::{proof::AdmissionKey, queues::WorkerLane};
use checklist_store_projects::Read;
use checklist_store_runtime::{Store, identity::IdentityService};
use serde_json::{Value, json};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use std::time::Instant;
use uuid::Uuid;

#[derive(Clone, Debug)]
pub(crate) struct OverheadSummary {
    pub(crate) iterations: u64,
    pub(crate) baseline_ms: f64,
    pub(crate) instrumented_ms: f64,
    pub(crate) overhead_ms: f64,
    pub(crate) overhead_per_iteration_ms: f64,
    pub(crate) overhead_pct: f64,
    pub(crate) baseline_alloc_bytes: u64,
    pub(crate) instrumented_alloc_bytes: u64,
    pub(crate) observer_target_db_queries_per_window: u64,
}

impl OverheadSummary {
    pub(crate) fn to_json(&self) -> Value {
        json!({
            "iterations": self.iterations,
            "baseline_ms": round2(self.baseline_ms),
            "instrumented_ms": round2(self.instrumented_ms),
            "overhead_ms": round2(self.overhead_ms),
            "overhead_per_iteration_ms": round2(self.overhead_per_iteration_ms),
            "overhead_pct": round2(self.overhead_pct),
            "baseline_alloc_bytes": self.baseline_alloc_bytes,
            "instrumented_alloc_bytes": self.instrumented_alloc_bytes,
            "observer_target_db_queries_per_window": self.observer_target_db_queries_per_window,
        })
    }
}

pub(crate) async fn measure_monitoring_overhead(
    endpoint: &PgConnectOptions,
    wf: &WorkloadFixture,
    iterations: u64,
) -> OverheadSummary {
    let direct_pool = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(endpoint.clone().database(&wf.db_name))
        .await
        .unwrap();
    let identity = wf.f.store.identity();
    let direct_store =
        Store::for_verified_primary(direct_pool.clone(), identity, AdmissionKey::new(&[53; 32]));
    let (direct_svc, _) = direct_identity_service(&direct_pool, identity);
    let tok = &wf.agent_a.access_token;
    let list_args = json!({"limit": 50, "detail_level": "compact"});
    let empty_lane = WorkerLane {
        kind: QUEUE_EMPTY_KIND,
        machine_id: None,
        owner: Uuid::new_v4(),
    };
    let direct = DirectInputs {
        svc: &direct_svc,
        store: &direct_store,
        tok,
        list_args: &list_args,
        empty_lane: &empty_lane,
    };
    let (baseline_ms, baseline_alloc_bytes) = run_direct_baseline(&direct, iterations).await;
    let (instrumented_ms, instrumented_alloc_bytes) =
        run_instrumented_loop(wf, tok, &list_args, &empty_lane, iterations).await;
    direct_pool.close().await;

    let overhead_ms = (instrumented_ms - baseline_ms).max(0.0);
    let overhead_pct = if baseline_ms > 0.0 {
        (overhead_ms / baseline_ms) * 100.0
    } else {
        0.0
    };
    OverheadSummary {
        iterations,
        baseline_ms,
        instrumented_ms,
        overhead_ms,
        overhead_per_iteration_ms: overhead_ms / iterations.max(1) as f64,
        overhead_pct,
        baseline_alloc_bytes,
        instrumented_alloc_bytes,
        observer_target_db_queries_per_window: 2,
    }
}

struct DirectInputs<'a> {
    svc: &'a IdentityService,
    store: &'a Store,
    tok: &'a str,
    list_args: &'a Value,
    empty_lane: &'a WorkerLane<'a>,
}

async fn run_direct_baseline(d: &DirectInputs<'_>, iterations: u64) -> (f64, u64) {
    let _ = d
        .svc
        .read_project_resource(d.tok, Read::Tickets(Some(PROJECT)), d.list_args)
        .await
        .unwrap();
    COUNTING_ALLOCATOR.reset_window();
    let started = Instant::now();
    for _ in 0..iterations {
        let _ = d
            .svc
            .read_project_resource(d.tok, Read::Tickets(Some(PROJECT)), d.list_args)
            .await
            .unwrap();
        let _ = d.store.claim_jobs(d.empty_lane, 4).await.unwrap();
    }
    (
        started.elapsed().as_secs_f64() * 1000.0,
        COUNTING_ALLOCATOR.snapshot().window_allocated_total_bytes,
    )
}

async fn run_instrumented_loop(
    wf: &WorkloadFixture,
    tok: &str,
    list_args: &Value,
    empty_lane: &WorkerLane<'_>,
    iterations: u64,
) -> (f64, u64) {
    let _ =
        wf.f.service
            .read_project_resource(tok, Read::Tickets(Some(PROJECT)), list_args)
            .await
            .unwrap();
    let mut alloc_bytes = 0_u64;
    let started = Instant::now();
    for _ in 0..iterations {
        let m = measure_workflow(wf, "read_ticket_page_compact", "reads", || async {
            let view =
                wf.f.service
                    .read_project_resource(tok, Read::Tickets(Some(PROJECT)), list_args)
                    .await
                    .unwrap();
            let _ = wf.f.store.claim_jobs(empty_lane, 4).await.unwrap();
            StepOutcome {
                useful_results: 50,
                empty_claims: 1,
                app_result_bytes: serde_json::to_vec(&view.data).unwrap().len() as u64,
            }
        })
        .await;
        alloc_bytes += m.memory.allocator_usage.window_allocated_total_bytes;
        let line = format!("{} {}", m.id, m.wire.query_count());
        verify_report_sanitized(&line).unwrap();
    }
    (started.elapsed().as_secs_f64() * 1000.0, alloc_bytes)
}

fn round2(val: f64) -> f64 {
    (val * 100.0).round() / 100.0
}
