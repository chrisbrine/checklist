//! Live disposable PG 19 negative proofs against shipped budgets and release/reset boundaries.

use super::budgets::{evaluate_measurement, find_budget};
use super::fixture::WorkloadFixture;
use super::pg_stats::{flush_workload_backend, observe_database, reset_database_stats};
use super::runner::{StepOutcome, WorkflowMeasurement, measure_workflow};
use super::window::{
    AttributionStatus, BuildIdentity, ObservationSnapshot, attribute_window, utc_now_rfc3339,
};
use super::workflows_ops::run_retention_step;
use crate::identity_fixture::PROJECT;
use checklist_store_projects::Read;
use serde_json::{Value, json};

pub(crate) async fn prove_acceptable_plan_excess_queries_and_bytes(wf: &WorkloadFixture) {
    let n_queries = prove_n_plus_one_queries(wf).await;
    let wide_bytes = prove_wide_row_bytes(wf).await;
    let ret_bytes = prove_retention_overfetch_bytes(wf).await;
    eprintln!(
        "CL-717 shipped-budget acceptable-plan proofs passed: task_context_n_plus_one_queries={n_queries} (caught), compact_wide_pg_bytes={wide_bytes} (caught), retention_overfetch_pg_bytes={ret_bytes} (caught)"
    );
}

fn assert_shipped_violation(m: &WorkflowMeasurement, id: &str, metric: &str) {
    let shipped = find_budget(id).expect("shipped workflow budget");
    let errs = evaluate_measurement(m, shipped);
    assert!(
        errs.iter().any(|e| e.contains(metric)),
        "expected shipped {id} ceiling failure on {metric}, got {errs:?}"
    );
}

async fn prove_n_plus_one_queries(wf: &WorkloadFixture) -> u64 {
    let sql = "SELECT id, revision FROM checklist.tickets WHERE project_id = $1 AND id = $2";
    assert_acceptable_index_plan(&wf.side_pool, sql, &[PROJECT, "t-q-001"]).await;
    let (tok, ctx_args) = (&wf.agent_a.access_token, json!({"task_id": "t-q-001"}));
    let _ =
        wf.f.service
            .workflow_read(tok, Some(PROJECT), "task_context", &ctx_args)
            .await
            .unwrap();
    let m = measure_workflow(wf, "read_task_context", "reads", || async {
        let val =
            wf.f.service
                .workflow_read(tok, Some(PROJECT), "task_context", &ctx_args)
                .await
                .unwrap();
        for idx in 1..=10_u32 {
            let tid = format!("t-q-{idx:03}");
            let _: (String, i64) = sqlx::query_as(sql)
                .bind(PROJECT)
                .bind(&tid)
                .fetch_one(&wf.f.pool)
                .await
                .unwrap();
        }
        StepOutcome {
            useful_results: 1,
            empty_claims: 0,
            app_result_bytes: serde_json::to_vec(&val).unwrap().len() as u64,
        }
    })
    .await;
    assert_shipped_violation(&m, "read_task_context", "queries");
    m.wire.query_count()
}

async fn prove_wide_row_bytes(wf: &WorkloadFixture) -> u64 {
    let sql = "SELECT id, title, brief, details::text \
               FROM checklist.tickets WHERE project_id = $1 ORDER BY id LIMIT 40";
    assert_acceptable_index_plan(&wf.side_pool, sql, &[PROJECT]).await;
    let (tok, list_args) = (
        &wf.agent_a.access_token,
        json!({"limit": 50, "detail_level": "compact"}),
    );
    let _ =
        wf.f.service
            .read_project_resource(tok, Read::Tickets(Some(PROJECT)), &list_args)
            .await
            .unwrap();
    let m = measure_workflow(wf, "read_ticket_page_compact", "reads", || async {
        let view =
            wf.f.service
                .read_project_resource(tok, Read::Tickets(Some(PROJECT)), &list_args)
                .await
                .unwrap();
        let _: Vec<(String, String, String, String)> = sqlx::query_as(sql)
            .bind(PROJECT)
            .fetch_all(&wf.f.pool)
            .await
            .unwrap();
        StepOutcome {
            useful_results: 50,
            empty_claims: 0,
            app_result_bytes: serde_json::to_vec(&view.data).unwrap().len() as u64,
        }
    })
    .await;
    assert_shipped_violation(&m, "read_ticket_page_compact", "pg_result_bytes");
    m.wire.pg_result_bytes
}

async fn prove_retention_overfetch_bytes(wf: &WorkloadFixture) -> u64 {
    let sql = "SELECT id, kind, state, details::text, summary::text \
               FROM checklist.storage_jobs ORDER BY id LIMIT 154";
    assert_acceptable_index_plan(&wf.side_pool, sql, &[]).await;
    let m = measure_workflow(wf, "retention_scan_turn", "retention", || async {
        run_retention_step(wf).await;
        let _: Vec<(String, String, String, String, String)> =
            sqlx::query_as(sql).fetch_all(&wf.f.pool).await.unwrap();
        StepOutcome {
            useful_results: 1,
            empty_claims: 0,
            app_result_bytes: 0,
        }
    })
    .await;
    assert_shipped_violation(&m, "retention_scan_turn", "pg_result_bytes");
    m.wire.pg_result_bytes
}

#[derive(Default)]
struct PlanWalk {
    has_seq_scan: bool,
    has_sort: bool,
    has_index_scan: bool,
    temp_written_blocks: u64,
}

async fn assert_acceptable_index_plan(pool: &sqlx::PgPool, sql: &str, params: &[&str]) {
    let mut tx = pool.begin().await.unwrap();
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
    let (mut walk, mut stack) = (PlanWalk::default(), vec![root]);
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
    // Keep build_commit="development" across both releases (matching deploys without --build-arg)
    // to prove executable_sha256 + process_started_at catch deploy/restart boundaries reliably.
    let mut build_r1 = wf.build.clone();
    build_r1.build_commit = "development".into();
    build_r1.executable_sha256 = Some("11".repeat(32));
    build_r1.process_started_at = Some("2026-12-17T04:00:00Z".into());
    let mut build_r2 = build_r1.clone();
    build_r2.executable_sha256 = Some("22".repeat(32));
    build_r2.process_started_at = Some("2026-12-18T19:00:00Z".into());

    let (r1_temp, snap_r2_start) =
        prove_r1_spill_and_deploy_boundary(wf, &build_r1, &build_r2).await;
    let reset_at = prove_bounded_r2_and_reset(wf, &build_r2, &snap_r2_start).await;
    eprintln!(
        "CL-717 live boundary proof passed: r1_temp_bytes={r1_temp}, r2_bounded_temp_bytes=0, reset_at={reset_at:?}",
    );
}

async fn prove_r1_spill_and_deploy_boundary(
    wf: &WorkloadFixture,
    build_r1: &BuildIdentity,
    build_r2: &BuildIdentity,
) -> (u64, ObservationSnapshot) {
    let snap_r1_before = take_snapshot(wf, build_r1, None).await;
    run_temp_spill_query(&wf.f.pool).await;
    let snap_r1_after = take_snapshot(wf, build_r1, None).await;
    let r1_win = attribute_window(&snap_r1_before, &snap_r1_after);
    assert_eq!(r1_win.status, AttributionStatus::Attributed);
    let r1_temp = r1_win.db_delta.as_ref().unwrap().temp_bytes;
    assert!(r1_temp > 0, "expected real PG temp_bytes > 0 in R1, got 0");

    let snap_r2_start = take_snapshot(wf, build_r2, None).await;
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
    build_r2: &BuildIdentity,
    snap_r2_start: &ObservationSnapshot,
) -> Option<String> {
    let _: i64 = sqlx::query_scalar("SELECT count(*) FROM checklist.projects")
        .fetch_one(&wf.f.pool)
        .await
        .unwrap();
    let snap_r2_end = take_snapshot(wf, build_r2, None).await;
    let r2_win = attribute_window(snap_r2_start, &snap_r2_end);
    assert_eq!(r2_win.status, AttributionStatus::Attributed);
    assert_eq!(
        r2_win.db_delta.as_ref().unwrap().temp_bytes,
        0,
        "historical R1 temp writes leaked"
    );

    let mut predated = snap_r2_start.clone();
    predated.observed_at_utc = "2026-12-18T18:59:59Z".into();
    let pre_start = attribute_window(&predated, &snap_r2_end);
    assert_eq!(
        pre_start.status,
        AttributionStatus::Invalidated("window_predates_process_start")
    );
    assert!(pre_start.db_delta.is_none());

    reset_database_stats(&wf.side_pool).await;
    let snap_post_reset = take_snapshot(wf, build_r2, None).await;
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
    build: &BuildIdentity,
    deploy_started_at: Option<String>,
) -> ObservationSnapshot {
    let pid = flush_workload_backend(&wf.f.pool, &wf.proxy).await;
    let mut ctrl = wf.control_pool.acquire().await.unwrap();
    let probe = observe_database(&mut ctrl, &wf.db_name, pid, deploy_started_at).await;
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
    let sql = "SELECT count(*) FROM (SELECT g, repeat('z', 256) AS pad \
               FROM generate_series(1, 5000) AS g ORDER BY pad, g DESC) AS spilled";
    let count: i64 = sqlx::query_scalar(sql).fetch_one(&mut *tx).await.unwrap();
    assert_eq!(count, 5000);
    tx.commit().await.unwrap();
}
