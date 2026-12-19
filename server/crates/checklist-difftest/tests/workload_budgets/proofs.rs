//! Live disposable PG 19 negative proofs: acceptable-plan regressions and reset/deploy boundaries.

use super::budgets::{WorkflowBudget, evaluate_measurement};
use super::fixture::WorkloadFixture;
use super::pg_stats::{flush_workload_backend, observe_database, reset_database_stats};
use super::runner::{StepOutcome, measure_workflow};
use super::window::{AttributionStatus, ObservationSnapshot, attribute_window, utc_now_rfc3339};
use crate::identity_fixture::PROJECT;
use serde_json::Value;

fn sample_budget(max_queries: u64, max_pg_result_bytes: u64) -> WorkflowBudget {
    WorkflowBudget {
        id: "read_task_context",
        category: "reads",
        max_queries,
        max_pg_result_bytes,
        max_app_result_bytes: 50_000,
        max_temp_bytes: 0,
        max_buffer_reads: 5_000,
        max_buffer_reads_per_result: Some(5_000.0),
        max_empty_claims: 0,
        max_tx_max_ms: 500.0,
        max_lock_wait_ms: 0,
        max_window_peak_alloc_bytes: 64 * 1024 * 1024,
    }
}

pub(crate) async fn prove_acceptable_plan_excess_queries_and_bytes(wf: &WorkloadFixture) {
    let n_queries = prove_n_plus_one_queries(wf).await;
    let wide_bytes = prove_wide_row_bytes(wf).await;
    eprintln!(
        "CL-717 acceptable-plan proofs passed: n_plus_one_queries={n_queries} (caught), wide_pg_bytes={wide_bytes} (caught)"
    );
}

async fn prove_n_plus_one_queries(wf: &WorkloadFixture) -> u64 {
    let sql = "SELECT id, revision FROM checklist.tickets WHERE project_id = $1 AND id = $2";
    assert_acceptable_index_plan(&wf.side_pool, sql, &[PROJECT, "t-q-001"]).await;
    let m = measure_workflow(wf, "read_task_context", "reads", || async {
        for idx in 1..=30_u32 {
            let tid = format!("t-q-{idx:03}");
            let _: (String, i64) = sqlx::query_as(sql)
                .bind(PROJECT)
                .bind(&tid)
                .fetch_one(&wf.f.pool)
                .await
                .unwrap();
        }
        StepOutcome {
            useful_results: 30,
            empty_claims: 0,
            app_result_bytes: 1_024,
        }
    })
    .await;
    let errs = evaluate_measurement(&m, &sample_budget(5, 50_000));
    assert!(
        errs.iter().any(|e| e.contains("queries")),
        "expected excess-query failure on acceptable Index Scan plan, got {errs:?} (queries={})",
        m.wire.query_count()
    );
    m.wire.query_count()
}

async fn prove_wide_row_bytes(wf: &WorkloadFixture) -> u64 {
    let sql = "SELECT id, title, brief, details::text \
               FROM checklist.tickets WHERE project_id = $1 ORDER BY id LIMIT 40";
    assert_acceptable_index_plan(&wf.side_pool, sql, &[PROJECT]).await;
    let m = measure_workflow(wf, "read_ticket_page_compact", "reads", || async {
        let rows: Vec<(String, String, String, String)> = sqlx::query_as(sql)
            .bind(PROJECT)
            .fetch_all(&wf.f.pool)
            .await
            .unwrap();
        StepOutcome {
            useful_results: rows.len() as u64,
            empty_claims: 0,
            app_result_bytes: 2_048,
        }
    })
    .await;
    let errs = evaluate_measurement(&m, &sample_budget(10, 4_096));
    assert!(
        errs.iter().any(|e| e.contains("pg_result_bytes")),
        "expected excess-bytes failure on acceptable Index Scan plan, got {errs:?} (bytes={})",
        m.wire.pg_result_bytes
    );
    m.wire.pg_result_bytes
}

struct PlanWalk {
    has_seq_scan: bool,
    has_sort: bool,
    has_index_scan: bool,
    temp_written_blocks: u64,
}

async fn assert_acceptable_index_plan(pool: &sqlx::PgPool, sql: &str, params: &[&str]) {
    let mut tx = pool.begin().await.unwrap();
    // On a 120-row fixture table PG prefers small seq/bitmap scans; disabling them
    // proves the query has a clean primary-key Index Scan with zero Sort and zero temp spills.
    sqlx::query("SET LOCAL enable_seqscan = off")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("SET LOCAL enable_bitmapscan = off")
        .execute(&mut *tx)
        .await
        .unwrap();
    let explain = format!("EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) {sql}");
    let mut query = sqlx::query_scalar::<_, Value>(sqlx::AssertSqlSafe(explain));
    for param in params {
        query = query.bind(*param);
    }
    let plan = query.fetch_one(&mut *tx).await.unwrap();
    tx.rollback().await.unwrap();
    let root = &plan[0]["Plan"];
    let walk = walk_plan(root);
    assert!(!walk.has_seq_scan, "expected no Seq Scan, got {root}");
    assert!(!walk.has_sort, "expected no Sort, got {root}");
    assert_eq!(
        walk.temp_written_blocks, 0,
        "expected 0 temp blocks, got {root}"
    );
    assert!(walk.has_index_scan, "expected Index Scan, got {root}");
}

fn walk_plan(root: &Value) -> PlanWalk {
    let mut walk = PlanWalk {
        has_seq_scan: false,
        has_sort: false,
        has_index_scan: false,
        temp_written_blocks: 0,
    };
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        let kind = node["Node Type"].as_str().unwrap_or("");
        walk.has_seq_scan |= kind == "Seq Scan";
        walk.has_sort |= kind == "Sort";
        walk.has_index_scan |= kind == "Index Scan" || kind == "Index Only Scan";
        walk.temp_written_blocks += node["Temp Written Blocks"].as_u64().unwrap_or(0);
        if let Some(children) = node["Plans"].as_array() {
            stack.extend(children.iter());
        }
    }
    walk
}

pub(crate) async fn prove_live_reset_and_deploy_boundary(wf: &WorkloadFixture) {
    let mut build_r1 = wf.build.clone();
    build_r1.build_commit = "release-r1-superseded".into();
    let mut build_r2 = wf.build.clone();
    build_r2.build_commit = "release-r2-current".into();

    let (r1_temp, snap_r2_start) =
        prove_r1_spill_and_deploy_boundary(wf, &build_r1, &build_r2).await;
    let reset_at = prove_bounded_r2_and_reset(wf, &build_r2, &snap_r2_start).await;
    eprintln!(
        "CL-717 live boundary proof passed: r1_temp_bytes={r1_temp}, r2_bounded_temp_bytes=0, reset_at={reset_at:?}",
    );
}

async fn prove_r1_spill_and_deploy_boundary(
    wf: &WorkloadFixture,
    build_r1: &super::window::BuildIdentity,
    build_r2: &super::window::BuildIdentity,
) -> (u64, ObservationSnapshot) {
    let snap_r1_before = take_snapshot(wf, build_r1, Some("2026-12-17T04:48:24Z".into())).await;
    run_temp_spill_query(&wf.f.pool).await;
    let snap_r1_after = take_snapshot(wf, build_r1, Some("2026-12-17T04:48:24Z".into())).await;
    let r1_win = attribute_window(&snap_r1_before, &snap_r1_after);
    assert_eq!(r1_win.status, AttributionStatus::Attributed);
    let r1_temp = r1_win.db_delta.as_ref().unwrap().temp_bytes;
    assert!(r1_temp > 0, "expected real PG temp_bytes > 0 in R1, got 0");

    let snap_r2_start = take_snapshot(wf, build_r2, Some("2026-12-18T19:00:00Z".into())).await;
    let cross_release = attribute_window(&snap_r1_before, &snap_r2_start);
    assert_eq!(
        cross_release.status,
        AttributionStatus::Invalidated("release_boundary_crossed")
    );
    assert!(cross_release.db_delta.is_none());
    (r1_temp, snap_r2_start)
}

async fn prove_bounded_r2_and_reset(
    wf: &WorkloadFixture,
    build_r2: &super::window::BuildIdentity,
    snap_r2_start: &ObservationSnapshot,
) -> Option<String> {
    let _: i64 = sqlx::query_scalar("SELECT count(*) FROM checklist.projects")
        .fetch_one(&wf.f.pool)
        .await
        .unwrap();
    let snap_r2_end = take_snapshot(wf, build_r2, Some("2026-12-18T19:00:00Z".into())).await;
    let r2_win = attribute_window(snap_r2_start, &snap_r2_end);
    assert_eq!(r2_win.status, AttributionStatus::Attributed);
    assert_eq!(
        r2_win.db_delta.as_ref().unwrap().temp_bytes,
        0,
        "historical R1 temp writes leaked into bounded R2 window"
    );

    reset_database_stats(&wf.side_pool).await;
    let snap_post_reset = take_snapshot(wf, build_r2, Some("2026-12-18T19:00:00Z".into())).await;
    assert!(snap_post_reset.resets.db_stats_reset.is_some());
    let across_reset = attribute_window(&snap_r2_end, &snap_post_reset);
    assert_eq!(
        across_reset.status,
        AttributionStatus::Invalidated("counter_reset_detected")
    );
    assert!(across_reset.db_delta.is_none());
    snap_post_reset.resets.db_stats_reset
}

async fn take_snapshot(
    wf: &WorkloadFixture,
    build: &super::window::BuildIdentity,
    deploy_started_at: Option<String>,
) -> ObservationSnapshot {
    flush_workload_backend(&wf.f.pool, &wf.proxy).await;
    let mut ctrl = wf.control_pool.acquire().await.unwrap();
    let probe = observe_database(&mut ctrl, &wf.db_name, deploy_started_at).await;
    ObservationSnapshot {
        observed_at_utc: utc_now_rfc3339(),
        build: build.clone(),
        resets: probe.reset_boundaries,
        db: probe.db_counters,
        statements: probe.statements,
    }
}

async fn run_temp_spill_query(pool: &sqlx::PgPool) {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SET LOCAL work_mem = '64kB'")
        .execute(&mut *tx)
        .await
        .unwrap();
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM (
             SELECT g, repeat('z', 256) AS pad
             FROM generate_series(1, 5000) AS g
             ORDER BY pad, g DESC
         ) AS spilled",
    )
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    assert_eq!(count, 5000);
    tx.commit().await.unwrap();
}
