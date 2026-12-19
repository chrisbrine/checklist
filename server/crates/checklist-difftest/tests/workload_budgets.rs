//! CL-717 runtime workload and memory budget guard by workflow and release.
//!
//! Complements `sql_plans` (query-plan shapes) and `workflow_effort_compare` (MCP effort)
//! by measuring live PostgreSQL 19 query counts, result bytes, temporary writes, buffer reads
//! per useful result, empty claims, transaction length, lock waits, separated process RSS /
//! allocator usage / container file cache, release-bounded windows, and monitoring overhead.

#[path = "object_retention/backup_identity.rs"]
mod backup_identity;
#[path = "identity_support/agent.rs"]
pub mod identity_fixture;

#[path = "workload_budgets/alloc.rs"]
mod alloc;
#[path = "workload_budgets/budget_table.rs"]
mod budget_table;
#[path = "workload_budgets/budgets.rs"]
mod budgets;
#[path = "workload_budgets/fixture.rs"]
mod fixture;
#[path = "workload_budgets/fixture_env.rs"]
mod fixture_env;
#[path = "workload_budgets/fixture_seed.rs"]
mod fixture_seed;
#[path = "workload_budgets/memory.rs"]
mod memory;
#[path = "workload_budgets/overhead.rs"]
mod overhead;
#[path = "workload_budgets/pg_stats.rs"]
mod pg_stats;
#[path = "workload_budgets/proofs.rs"]
mod proofs;
#[path = "workload_budgets/report.rs"]
mod report;
#[path = "workload_budgets/runner.rs"]
mod runner;
#[path = "retention_records/s3_loopback.rs"]
mod s3_loopback;
#[path = "workload_budgets/unit_tests.rs"]
mod unit_tests;
#[path = "workload_budgets/window.rs"]
mod window;
#[path = "workload_budgets/wire.rs"]
mod wire;
#[path = "workload_budgets/wire_relay.rs"]
mod wire_relay;
#[path = "workload_budgets/workflows_core.rs"]
mod workflows_core;
#[path = "workload_budgets/workflows_ops.rs"]
mod workflows_ops;

#[global_allocator]
pub(crate) static COUNTING_ALLOCATOR: alloc::CountingAllocator = alloc::CountingAllocator::new();

use budgets::{evaluate_all, verify_bounded_labels, verify_report_sanitized};
use fixture::{WorkloadFixture, test_database_endpoint};
use memory::MemorySeparation;
use pg_stats::{flush_workload_backend, observe_database};
use report::{ReportInputs, build_report};
use serde_json::json;
use std::time::Instant;
use window::utc_now_rfc3339;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn workload_budgets_six_workflows_pass_and_stay_sanitized() {
    let Some(endpoint) = test_database_endpoint() else {
        eprintln!("workload_budgets skipped: CHECKLIST_TEST_DATABASE_URL unset");
        return;
    };
    let wf = WorkloadFixture::new(&endpoint).await;
    let started_utc = utc_now_rfc3339();
    let started = Instant::now();
    let measurements = run_all_six_workflow_classes(&wf).await;
    verify_lock_and_build_identity(&wf, &measurements).await;
    finalize_and_assert_report(&wf, &started_utc, started, &measurements).await;
}

async fn run_all_six_workflow_classes(wf: &WorkloadFixture) -> Vec<runner::WorkflowMeasurement> {
    let mut measurements = Vec::new();
    measurements.extend(workflows_core::run_reads(wf).await);
    measurements.extend(workflows_core::run_claims(wf).await);
    measurements.extend(workflows_core::run_change_feeds(wf).await);
    measurements.extend(workflows_ops::run_retention(wf).await);
    measurements.extend(workflows_ops::run_background_queues(wf).await);
    measurements.extend(workflows_ops::run_backups(wf).await);
    measurements
}

async fn verify_lock_and_build_identity(
    wf: &WorkloadFixture,
    measurements: &[runner::WorkflowMeasurement],
) {
    let lock_row = measurements
        .iter()
        .find(|m| m.id == "claim_work_lock_wait")
        .expect("lock wait probe row");
    assert!(
        lock_row.lock_waits.wait_episodes >= 1 && lock_row.lock_waits.max_wait_ms >= 5,
        "expected lock-wait probe to observe PostgreSQL Lock wait, got {:?}",
        lock_row.lock_waits
    );
    let diag =
        wf.f.service
            .compatibility_read(
                &wf.f.owner.access_token,
                None,
                "diagnostics_summary",
                &json!({}),
            )
            .await
            .unwrap();
    assert_eq!(diag["service"]["build_id"], wf.build.build_commit);
}

async fn finalize_and_assert_report(
    wf: &WorkloadFixture,
    started_utc: &str,
    started: Instant,
    measurements: &[runner::WorkflowMeasurement],
) {
    flush_workload_backend(&wf.f.pool, &wf.proxy).await;
    let mut ctrl = wf.control_pool.acquire().await.unwrap();
    let end_probe = observe_database(&mut ctrl, &wf.db_name, None).await;
    let summary_mem = MemorySeparation::capture(&COUNTING_ALLOCATOR);
    let report = build_report(&ReportInputs {
        build: &wf.build,
        corpus: &wf.corpus,
        started_at_utc: started_utc,
        ended_at_utc: &utc_now_rfc3339(),
        duration_ms: started.elapsed().as_secs_f64() * 1000.0,
        resets: &end_probe.reset_boundaries,
        summary_memory: &summary_mem,
        measurements,
        overhead: None,
    });
    let serialized = serde_json::to_string_pretty(&report).unwrap();
    verify_report_sanitized(&serialized).expect("report must be sanitized");
    verify_bounded_labels(&report).expect("report must use bounded labels");
    if let Some(out_path) = std::env::var_os("CHECKLIST_WORKLOAD_OUT_PATH") {
        std::fs::write(out_path, &serialized).expect("write workload JSON report");
    }
    print_summary(measurements, &wf.db_name);
    if let Err(violations) = evaluate_all(measurements) {
        panic!("workload budget violations:\n{}", violations.join("\n"));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acceptable_plan_excess_queries_and_excess_bytes_are_detected() {
    let Some(endpoint) = test_database_endpoint() else {
        eprintln!("workload_budgets skipped: CHECKLIST_TEST_DATABASE_URL unset");
        return;
    };
    let wf = WorkloadFixture::new(&endpoint).await;
    proofs::prove_acceptable_plan_excess_queries_and_bytes(&wf).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_pg_reset_and_deploy_boundary_prevent_historical_misattribution() {
    let Some(endpoint) = test_database_endpoint() else {
        eprintln!("workload_budgets skipped: CHECKLIST_TEST_DATABASE_URL unset");
        return;
    };
    let wf = WorkloadFixture::new(&endpoint).await;
    proofs::prove_live_reset_and_deploy_boundary(&wf).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn monitoring_overhead_is_measured_and_bounded() {
    let Some(endpoint) = test_database_endpoint() else {
        eprintln!("workload_budgets skipped: CHECKLIST_TEST_DATABASE_URL unset");
        return;
    };
    let wf = WorkloadFixture::new(&endpoint).await;
    let summary = overhead::measure_monitoring_overhead(&endpoint, &wf, 10).await;
    eprintln!(
        "CL-717 monitoring overhead ({} iters): baseline={:.2}ms instrumented={:.2}ms overhead={:.2}ms ({:.1}%, {:.2}ms/iter) alloc_base={} alloc_inst={}",
        summary.iterations,
        summary.baseline_ms,
        summary.instrumented_ms,
        summary.overhead_ms,
        summary.overhead_pct,
        summary.overhead_per_iteration_ms,
        summary.baseline_alloc_bytes,
        summary.instrumented_alloc_bytes,
    );
    assert!(summary.baseline_ms > 0.0 && summary.instrumented_ms > 0.0);
    assert!(
        summary.overhead_per_iteration_ms < 50.0,
        "monitoring overhead exceeded 50ms/iter ceiling: {:.2}ms",
        summary.overhead_per_iteration_ms
    );
}

fn print_summary(measurements: &[runner::WorkflowMeasurement], db_name: &str) {
    eprintln!("CL-717 workload_budgets summary (db={db_name}):");
    for m in measurements {
        eprintln!(
            "  {:28} cat={:17} q={:>3} pgB={:>6} appB={:>6} tmpB={:>4} buf={:>5} buf/r={:>7} empty={} txMax={:>6.2}ms lock={}ms peakAlloc={}KiB rss={}KiB",
            m.id,
            m.category,
            m.wire.query_count(),
            m.wire.pg_result_bytes,
            m.outcome.app_result_bytes,
            m.temp_bytes(),
            m.buffer_reads(),
            m.buffer_reads_per_useful_result()
                .map_or_else(|| "n/a".into(), |v| format!("{v:.1}")),
            m.outcome.empty_claims,
            m.wire.tx_max_us as f64 / 1000.0,
            m.lock_waits.max_wait_ms,
            m.memory.allocator_usage.window_peak_allocated_bytes / 1024,
            m.memory.process_rss.rss_bytes.unwrap_or(0) / 1024,
        );
    }
}
