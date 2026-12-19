//! Acceptance 1 of CL-714: the legacy worker loop and the routed lane driver under
//! the same idle and burst workloads, each on a fresh store. Two processes are
//! modelled like production: the application worker (five lanes, woken by change
//! and job notifications and a 5 s timer) and the recovery worker (four lanes on a
//! 5 s loop). All times scale with CL714_BENCH_SCALE (default 0.1); the idle phase
//! lasts 300 s and change wakes arrive every 21 s at scale 1, as on production.

use super::bench_workers::{Counters, Process, legacy, routed, specs};
use super::identity_fixture::Fixture;
use super::support::{AbortOnDrop, job, pool};
use checklist_store_runtime::{
    Store,
    production::{LaneDriver, Timing},
    queues::enqueue_job,
};
use sqlx::PgPool;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::{Instant, sleep};
use uuid::Uuid;

const JOBS: usize = 200;

fn scale() -> f64 {
    std::env::var("CL714_BENCH_SCALE")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0.1)
}

fn scaled(seconds: f64) -> Duration {
    Duration::from_secs_f64(seconds * scale())
}

fn processes() -> [Process; 2] {
    let server = [
        ("b_ops", 3),
        ("b_del", 2),
        ("b_notice", 1),
        ("b_closed", 1),
        ("b_media", 1),
    ];
    let private = [
        ("b_private", 1),
        ("b_retain", 1),
        ("b_clear", 1),
        ("b_bytes", 1),
    ];
    [
        Process {
            lanes: server.to_vec(),
            wakes: true,
            reclaims: true,
        },
        Process {
            lanes: private.to_vec(),
            wakes: false,
            reclaims: false,
        },
    ]
}

fn timing() -> Timing {
    let p = Timing::PRODUCTION;
    Timing {
        fallback_min: scaled(p.fallback_min.as_secs_f64()),
        fallback_max: scaled(p.fallback_max.as_secs_f64()),
        retry: scaled(p.retry.as_secs_f64()),
        blocked: scaled(p.blocked.as_secs_f64()),
    }
}

async fn start(f: &Fixture, routed_mode: bool, counters: &Arc<Counters>) -> Vec<AbortOnDrop> {
    let mut tasks = Vec::new();
    for (index, process) in processes().into_iter().enumerate() {
        let (store, c, listener) = (f.store.clone(), counters.clone(), pool(f, 1).await);
        tasks.push(spawn_worker(
            (process, index),
            store,
            listener,
            c,
            routed_mode,
        ));
    }
    tasks
}

/// The second process is the recovery worker, whose turns also keep housekeeping.
fn spawn_worker(
    (process, index): (Process, usize),
    store: Arc<Store>,
    listener: PgPool,
    c: Arc<Counters>,
    routed_mode: bool,
) -> AbortOnDrop {
    if !routed_mode {
        let tick = scaled(5.0);
        return AbortOnDrop(tokio::spawn(async move {
            legacy(&store, &process, tick, listener, &c).await
        }));
    }
    let lanes = LaneDriver::spawn(specs(&process), listener, timing());
    let lanes = match index {
        1 => lanes.with_housekeeping(scaled(5.0)),
        _ => lanes,
    };
    AbortOnDrop(tokio::spawn(async move {
        routed(&store, &process, lanes, &c).await
    }))
}

/// Deterministic exponential gaps around `mean` and a lane pick per job.
fn workload() -> Vec<(Duration, &'static str)> {
    let kinds = ["b_ops"; 10]
        .into_iter()
        .chain(["b_del"; 2])
        .chain(["b_notice"; 4]);
    let kinds: Vec<_> = kinds
        .chain(["b_closed"; 2])
        .chain(["b_media", "b_private"])
        .collect();
    let mut seed: u64 = 0x05ee_d714;
    (0..JOBS)
        .map(|index| {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let unit = ((seed >> 11) as f64 / (1u64 << 53) as f64).max(1e-9);
            let gap = Duration::from_secs_f64(-unit.ln() * 0.05);
            (gap, kinds[index % kinds.len()])
        })
        .collect()
}

async fn idle_phase(f: &Fixture) {
    let deadline = Instant::now() + scaled(300.0);
    while Instant::now() < deadline {
        sleep(scaled(21.0)).await;
        sqlx::query("SELECT pg_notify('checklist_changes', '')")
            .execute(&f.pool)
            .await
            .unwrap();
    }
}

async fn burst_phase(f: &Fixture, counters: &Counters) {
    for (gap, kind) in workload() {
        sleep(gap).await;
        let target = Uuid::new_v4().to_string();
        let mut tx = f.pool.begin().await.unwrap();
        enqueue_job(&mut tx, &job(kind, &target)).await.unwrap();
        sqlx::query("SELECT pg_notify('checklist_jobs', ''), pg_notify('checklist_changes', '')")
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        counters
            .enqueued
            .lock()
            .unwrap()
            .insert(target, Instant::now());
    }
    let deadline = Instant::now() + Duration::from_secs(60);
    while counters
        .completes
        .load(std::sync::atomic::Ordering::Relaxed)
        < JOBS as u64
    {
        assert!(Instant::now() < deadline, "burst not drained");
        sleep(Duration::from_millis(20)).await;
    }
    sleep(scaled(20.0)).await;
}

fn percentile(sorted: &[Duration], p: f64) -> f64 {
    let rank = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted
        .get(rank)
        .map_or(f64::NAN, |d| d.as_secs_f64() * 1000.0)
}

fn print_phase(mode: &str, phase: &str, start: [u64; 6], end: [u64; 6], seconds: f64) {
    let d: Vec<u64> = end.iter().zip(start).map(|(e, s)| e - s).collect();
    let transactions = d[0] + d[2] + d[3] + d[4];
    println!(
        "{mode:7} {phase:5} secs={seconds:7.1} claims={} useful={} empty={} probes={} reclaims={} worker_tx={transactions} client_db_ms={:.1}",
        d[0],
        d[1],
        d[0] - d[1],
        d[2],
        d[3],
        d[5] as f64 / 1000.0
    );
}

pub(crate) async fn legacy_and_routed_under_one_workload() {
    for routed_mode in [false, true] {
        let mode = if routed_mode { "routed" } else { "legacy" };
        let f = Fixture::new().await;
        let stats = super::bench_stats::Stats::open(&f).await;
        let counters = Arc::new(Counters::default());
        let workers = start(&f, routed_mode, &counters).await;
        let (begin, idle_start) = (counters.snapshot(), Instant::now());
        idle_phase(&f).await;
        let (idle_end, burst_start) = (counters.snapshot(), Instant::now());
        burst_phase(&f, &counters).await;
        let burst_end = counters.snapshot();
        let burst_secs = burst_start.elapsed().as_secs_f64();
        drop(workers);
        print_phase(
            mode,
            "idle",
            begin,
            idle_end,
            (burst_start - idle_start).as_secs_f64(),
        );
        print_phase(mode, "burst", idle_end, burst_end, burst_secs);
        let mut latencies = counters.latencies.lock().unwrap().clone();
        latencies.sort();
        println!(
            "{mode:7} enqueue_to_claim_ms n={} p50={:.1} p95={:.1} max={:.1}",
            latencies.len(),
            percentile(&latencies, 0.5),
            percentile(&latencies, 0.95),
            percentile(&latencies, 1.0)
        );
        stats.report(&f, mode).await;
    }
}
