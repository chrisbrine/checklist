//! Acceptance [2]: retrieval quality (precision/recall/F1), p95 latency vs `task_list`, and zero-mutation proof.

use super::env::{Cl725Env, EPIC_STORAGE, Mcp, PROJECT, TicketSpec, json};
use std::collections::BTreeSet;
use std::time::Instant;

struct EvalQuery {
    title: &'static str,
    body: &'static str,
    expected_keys: &'static [&'static str],
    expected_dup: Option<&'static str>,
}

const EVAL_QUERIES: &[EvalQuery] = &[
    EvalQuery {
        title: "Fix stale cursor reset dropping search filters on task_list",
        body: "Preserve active filter predicates across CURSOR_RESET during ticket paging.",
        expected_keys: &["CL-901", "CL-902"],
        expected_dup: Some("CL-901"),
    },
    EvalQuery {
        title: "Incremental Garage object delta sealing for backup upgrades",
        body: "Seal missing managed objects against prior backup manifest SHA-256.",
        expected_keys: &["CL-903", "CL-904"],
        expected_dup: Some("CL-903"),
    },
    EvalQuery {
        title: "Resume interrupted attachment upload across container broker restart",
        body: "Reconcile stalled S3 PUT admissions using command_status recovery state.",
        expected_keys: &["CL-905", "CL-906"],
        expected_dup: Some("CL-905"),
    },
    EvalQuery {
        title: "Keep urgent owner directions visible during routine my_work flood",
        body: "Prevent low-priority notifications from burying blocking owner messages.",
        expected_keys: &["CL-907", "CL-908"],
        expected_dup: Some("CL-907"),
    },
];

const SIGNAL_TICKETS: &[(&str, &str, &str, &str, &str)] = &[
    (
        "b-901",
        "CL-901",
        "queued",
        "Fix stale cursor reset losing search filters on task_list",
        "Preserve active text and status filters when CURSOR_RESET occurs during ticket paging.",
    ),
    (
        "b-902",
        "CL-902",
        "done",
        "Cursor reset recovery for filtered ticket pagination",
        "Completed fix preserving pagination filter state across CURSOR_RESET.",
    ),
    (
        "b-903",
        "CL-903",
        "queued",
        "Incremental Garage object delta sealing during backup upgrades",
        "Seal only unsealed managed objects missing from base backup manifest SHA-256.",
    ),
    (
        "b-904",
        "CL-904",
        "done",
        "Reflink content-addressed backup object sealing in Garage",
        "Completed incremental_v2 backup sealing with SHA-256 manifests.",
    ),
    (
        "b-905",
        "CL-905",
        "active",
        "Resume interrupted attachment upload after broker restart",
        "Use command_status upload_reconciliation to finish stalled S3 PUT admissions.",
    ),
    (
        "b-906",
        "CL-906",
        "done",
        "Verify stalled S3 PUT uploads on commit recovery",
        "Completed upload reconciliation for stalled managed transfers.",
    ),
    (
        "b-907",
        "CL-907",
        "active",
        "Keep urgent owner directions visible when routine notes flood my_work",
        "Separate blocking owner messages from routine activity updates in my_work.",
    ),
    (
        "b-908",
        "CL-908",
        "queued",
        "Prioritize unread owner directions in session_inbox view",
        "Surface actionable owner directions ahead of routine notifications.",
    ),
];

pub(super) async fn run(env: &Cl725Env, mcp: &mut Mcp) {
    seed_benchmark_corpus(env).await;
    let before = db_counts(&env.fixture.pool).await;
    let (rel_metrics, list_metrics) = measure_retrieval_quality(env, mcp).await;
    let (rel_p50, rel_p95, list_p50, list_p95) = measure_p95_latency(env, mcp).await;
    let after = db_counts(&env.fixture.pool).await;
    assert_eq!(before, after, "task_find_related must perform zero writes");
    eprintln!(
        "CL-725 benchmark: task_find_related P={:.2} R={:.2} F1={:.2} dup_acc={:.2} p50={:.2}ms p95={:.2}ms | task_list P={:.2} R={:.2} F1={:.2} p50={:.2}ms p95={:.2}ms",
        rel_metrics.0,
        rel_metrics.1,
        rel_metrics.2,
        rel_metrics.3,
        rel_p50,
        rel_p95,
        list_metrics.0,
        list_metrics.1,
        list_metrics.2,
        list_p50,
        list_p95
    );
    assert!(rel_metrics.1 >= 0.85, "recall too low: {rel_metrics:?}");
    assert!(rel_metrics.0 >= 0.70, "precision too low: {rel_metrics:?}");
    assert!(
        rel_metrics.2 > list_metrics.2,
        "task_find_related F1 must outperform task_list substring search"
    );
    assert_eq!(rel_metrics.3, 1.0, "exact duplicate accuracy must be 1.0");
    assert!(rel_p95 < 250.0, "p95 latency exceeded bound: {rel_p95:.2}ms");
}

async fn seed_benchmark_corpus(env: &Cl725Env) {
    for &(id, key, status, title, brief) in SIGNAL_TICKETS {
        let acc = json!(["Verify target requirement"]);
        env.insert_ticket(TicketSpec::active(id, key, status, title, brief, acc))
            .await;
    }
    for i in 0..24 {
        let id = format!("b-decoy-{i}");
        let key = format!("CL-{}", 920 + i);
        let title = format!("Routine server check and ticket update item {i}");
        let brief = format!("Standard unrelated subsystem maintenance task {i} for telemetry.");
        let acc = json!(["Pass routine subsystem check"]);
        let spec = TicketSpec::active(&id, &key, "queued", &title, &brief, acc).with_epic(EPIC_STORAGE);
        env.insert_ticket(spec).await;
    }
}

async fn measure_retrieval_quality(
    env: &Cl725Env,
    mcp: &mut Mcp,
) -> ((f64, f64, f64, f64), (f64, f64, f64)) {
    let (mut rel_tp, mut rel_fp, mut rel_fn, mut dup_ok) = (0, 0, 0, 0);
    let (mut list_tp, mut list_fp, mut list_fn) = (0, 0, 0);
    for q in EVAL_QUERIES {
        let expected: BTreeSet<&str> = q.expected_keys.iter().copied().collect();
        let out = env
            .call_ok(
                mcp,
                "task_find_related",
                json!({"project_id": PROJECT, "title": q.title, "body": q.body, "limit": 10}),
            )
            .await;
        assert_eq!(
            out["automatic_actions"],
            json!({"merged": false, "created": false, "assigned": false, "remote_model_called": false})
        );
        let cands = out["candidates"].as_array().unwrap();
        let got: BTreeSet<&str> = cands.iter().filter_map(|c| c["key"].as_str()).collect();
        accumulate(&expected, &got, &mut rel_tp, &mut rel_fp, &mut rel_fn);
        if let Some(exp_dup) = q.expected_dup
            && cands
                .first()
                .is_some_and(|c| c["key"] == exp_dup && c["classification"] == "likely_duplicate")
        {
            dup_ok += 1;
        }
        let listed = env
            .call_ok(mcp, "task_list", json!({"project_id": PROJECT, "text": q.title}))
            .await;
        let list_got: BTreeSet<&str> = listed["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["key"].as_str())
            .collect();
        accumulate(&expected, &list_got, &mut list_tp, &mut list_fp, &mut list_fn);
    }
    let (rp, rr, rf1) = prf1(rel_tp, rel_fp, rel_fn);
    let (lp, lr, lf1) = prf1(list_tp, list_fp, list_fn);
    ((rp, rr, rf1, dup_ok as f64 / EVAL_QUERIES.len() as f64), (lp, lr, lf1))
}

async fn measure_p95_latency(env: &Cl725Env, mcp: &mut Mcp) -> (f64, f64, f64, f64) {
    let mut rel_ms = Vec::with_capacity(20);
    let mut list_ms = Vec::with_capacity(20);
    for i in 0..20 {
        let q = &EVAL_QUERIES[i % EVAL_QUERIES.len()];
        let t0 = Instant::now();
        let _ = env
            .call_ok(
                mcp,
                "task_find_related",
                json!({"project_id": PROJECT, "title": q.title, "body": q.body, "limit": 10}),
            )
            .await;
        rel_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
        let t1 = Instant::now();
        let _ = env
            .call_ok(mcp, "task_list", json!({"project_id": PROJECT, "text": "cursor"}))
            .await;
        list_ms.push(t1.elapsed().as_secs_f64() * 1000.0);
    }
    (
        percentile(&mut rel_ms, 50),
        percentile(&mut rel_ms, 95),
        percentile(&mut list_ms, 50),
        percentile(&mut list_ms, 95),
    )
}

fn accumulate(
    exp: &BTreeSet<&str>,
    got: &BTreeSet<&str>,
    tp: &mut usize,
    fp: &mut usize,
    fn_: &mut usize,
) {
    *tp += exp.intersection(got).count();
    *fp += got.difference(exp).count();
    *fn_ += exp.difference(got).count();
}

fn prf1(tp: usize, fp: usize, fn_: usize) -> (f64, f64, f64) {
    let p = if tp + fp == 0 { 0.0 } else { tp as f64 / (tp + fp) as f64 };
    let r = if tp + fn_ == 0 { 0.0 } else { tp as f64 / (tp + fn_) as f64 };
    let f1 = if p + r == 0.0 { 0.0 } else { 2.0 * p * r / (p + r) };
    (p, r, f1)
}

fn percentile(vals: &mut [f64], pct: usize) -> f64 {
    vals.sort_by(f64::total_cmp);
    let idx = ((vals.len() * pct).saturating_sub(1)) / 100;
    vals[idx.min(vals.len() - 1)]
}

async fn db_counts(pool: &sqlx::PgPool) -> (i64, i64, i64, i64, i64) {
    sqlx::query_as(
        "SELECT (SELECT count(*) FROM checklist.tickets),
                (SELECT count(*) FROM checklist.relations),
                (SELECT count(*) FROM checklist.attempts),
                (SELECT count(*) FROM checklist.messages),
                (SELECT count(*) FROM checklist.events)",
    )
    .fetch_one(pool)
    .await
    .unwrap()
}
