//! Scale, peak-memory, DB-row, and latency measurements for CL-716 acceptance item 1.

use super::harness::{BoundedEnv, bulk_seed_interleaved_events, revoke_default_projects};
use super::harness_metrics::{CallMetrics, log_metric};
use checklist_store_activity_service::activity::ChangesQuery;
use serde_json::Value;

const PAYLOAD_BYTES: i32 = 2048;

pub(super) async fn scale_curve_1_to_64_projects() {
    for count in [1usize, 8, 16, 32, 64] {
        let env = BoundedEnv::new().await;
        revoke_default_projects(&env.fixture.pool, &env.worker_a.issuer_id).await;
        let projects = env.seed_projects_and_claims(count, true).await;
        bulk_seed_interleaved_events(&env.fixture.pool, &projects, 400, PAYLOAD_BYTES, false).await;
        let (reply, metrics) = env.measure_call(&env.worker_a, my_work_query(100)).await;
        assert_eq!(reply["scope"]["project_count"], count);
        assert_eq!(reply["count"], 100);
        assert_eq!(reply["has_more"], true);
        assert!(
            metrics.rows.events <= 2_500,
            "events rows must stay bounded as projects rise (p={count}, rows={})",
            metrics.rows.events
        );
        log_metric(&format!("interleaved_p{count}"), count, &reply, metrics);
    }
}

pub(super) async fn scale_64_projects_full_scope() {
    let env = BoundedEnv::new().await;
    revoke_default_projects(&env.fixture.pool, &env.worker_a.issuer_id).await;
    let projects = env.seed_projects_and_claims(64, true).await;
    bulk_seed_interleaved_events(&env.fixture.pool, &projects, 400, PAYLOAD_BYTES, false).await;
    let (reply, metrics) = env.measure_call(&env.worker_a, my_work_query(100)).await;
    assert_eq!(reply["scope"]["project_count"], 64);
    assert_eq!(reply["count"], 100);
    assert_eq!(reply["has_more"], true);
    assert!(
        metrics.rows.events <= 2_500,
        "expected bounded events rows, got {}",
        metrics.rows.events
    );
    assert!(
        metrics.call_peak_live_bytes > 0 && metrics.call_peak_live_bytes < 25 * 1024 * 1024,
        "per-call peak live heap must stay bounded (<25 MiB vs ~90 MiB before), got {} bytes",
        metrics.call_peak_live_bytes
    );
    log_metric("full_64_interleaved", 64, &reply, metrics);
}

pub(super) async fn scale_64_projects_reverse_order() {
    let env = BoundedEnv::new().await;
    revoke_default_projects(&env.fixture.pool, &env.worker_a.issuer_id).await;
    let projects = env.seed_projects_and_claims(64, true).await;
    bulk_seed_interleaved_events(&env.fixture.pool, &projects, 400, PAYLOAD_BYTES, true).await;
    let (reply, metrics) = env.measure_call(&env.worker_a, my_work_query(100)).await;
    assert_eq!(reply["scope"]["project_count"], 64);
    assert_eq!(reply["count"], 100);
    assert_eq!(reply["has_more"], true);
    assert_eq!(reply["changes"][0]["project_id"], "cl716-p-63");
    assert!(
        metrics.rows.events <= 2_500,
        "reverse-order events rows must stay bounded, got {}",
        metrics.rows.events
    );
    assert!(
        metrics.rows.tickets <= 64,
        "only the 1 retained project's ticket should hydrate (rows={})",
        metrics.rows.tickets
    );
    log_metric("full_64_reverse", 64, &reply, metrics);
}

pub(super) async fn scale_single_busy_project_in_64_scope() {
    let env = BoundedEnv::new().await;
    revoke_default_projects(&env.fixture.pool, &env.worker_a.issuer_id).await;
    let projects = env.seed_projects_and_claims(64, true).await;
    let busy = vec![projects[37].clone()];
    bulk_seed_interleaved_events(&env.fixture.pool, &busy, 1200, PAYLOAD_BYTES, false).await;
    let (reply, metrics) = env.measure_call(&env.worker_a, my_work_query(100)).await;
    assert_single_busy_64_reply(&reply, &metrics, &projects[37]);
    log_metric("single_busy_in_64", 64, &reply, metrics);

    let explicit = ChangesQuery {
        project: Some(&projects[37]),
        task: None,
        triage: None,
        scope: Some("my_work"),
        cursor: None,
        limit: Some(100),
    };
    let (single_reply, single_metrics) = env.measure_call(&env.worker_a, explicit).await;
    assert_eq!(single_reply["count"], 100);
    assert_eq!(single_reply["has_more"], true);
    assert!(single_metrics.rows.events <= 2_000);
    log_metric("single_busy_explicit", 1, &single_reply, single_metrics);
}

fn assert_single_busy_64_reply(reply: &Value, metrics: &CallMetrics, busy_project: &str) {
    assert_eq!(reply["scope"]["project_count"], 64);
    assert_eq!(reply["count"], 100);
    assert_eq!(reply["has_more"], true);
    let changes = reply["changes"].as_array().unwrap();
    assert!(changes.iter().all(|c| c["project_id"] == busy_project));
    assert!(
        metrics.rows.events <= 2_000,
        "events={}",
        metrics.rows.events
    );
    assert!(
        metrics.rows.tickets <= 64,
        "only the busy project's ticket hydrates (rows={})",
        metrics.rows.tickets
    );
}

pub(super) async fn scale_sparse_64_projects() {
    let env = BoundedEnv::new().await;
    revoke_default_projects(&env.fixture.pool, &env.worker_a.issuer_id).await;
    let projects = env.seed_projects_and_claims(64, true).await;
    let active: Vec<String> = [0usize, 7, 19, 31, 44, 58, 63]
        .into_iter()
        .map(|i| projects[i].clone())
        .collect();
    bulk_seed_interleaved_events(&env.fixture.pool, &active, 3, PAYLOAD_BYTES, false).await;
    let (reply, metrics) = env.measure_call(&env.worker_a, my_work_query(50)).await;
    assert_eq!(reply["scope"]["project_count"], 64);
    assert_eq!(reply["count"], 21);
    assert_eq!(reply["has_more"], false);
    assert!(
        metrics.rows.events <= 400,
        "sparse events={}",
        metrics.rows.events
    );
    assert!(
        metrics.rows.tickets <= 7 * 64,
        "only the 7 active sparse projects should hydrate tickets, not all 64 (rows={})",
        metrics.rows.tickets
    );
    log_metric("sparse_64", 64, &reply, metrics);
}

fn my_work_query(limit: i64) -> ChangesQuery<'static> {
    ChangesQuery {
        project: None,
        task: None,
        triage: None,
        scope: Some("my_work"),
        cursor: None,
        limit: Some(limit),
    }
}
