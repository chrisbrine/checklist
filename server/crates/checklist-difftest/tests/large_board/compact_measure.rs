//! CL-715 cost measurement on the representative board: per read kind, the SQL-to-Rust
//! wire bytes, SQL statements and rows of one warm read, and the time, allocated bytes and
//! peak live bytes of single and concurrent readers. It prints `CL715 measure` lines and
//! runs on request: `--ignored --nocapture compact_read_costs`.
use super::alloc_meter::AllocWindow;
use super::compact_oracle::{MIXED, TITLE};
use super::compact_reads::read;
use super::compact_seed::seed_board;
use super::wire_meter::{WireMeter, WireTotals};
use super::*;
use sqlx::Connection;
use std::time::{Duration, Instant};

const SINGLE_READS: usize = 40;
const READERS: usize = 8;
const READS_EACH: usize = 10;

struct Costs {
    times: Vec<Duration>,
    allocated: usize,
    peak: usize,
}

fn cases() -> [(&'static str, Value); 4] {
    [
        ("title", json!({"limit":200,"fields":TITLE})),
        ("compact", json!({"limit":200,"detail_level":"compact"})),
        ("mixed", json!({"limit":200,"fields":MIXED})),
        ("full", json!({"limit":200})),
    ]
}

fn p(times: &mut [Duration], quantile: f64) -> f64 {
    times.sort();
    let index = ((times.len() as f64 * quantile).ceil() as usize).clamp(1, times.len()) - 1;
    times[index].as_secs_f64() * 1000.0
}

async fn wire(meter: &WireMeter, args: &Value) -> WireTotals {
    let mut db = meter.connect().await;
    read(&mut db, PROJECT, args).await;
    let before = meter.totals();
    read(&mut db, PROJECT, args).await;
    meter.totals().since(before)
}

async fn single(f: &Fixture, args: &Value) -> Costs {
    let mut db = PgConnection::connect_with(&f.pool.connect_options())
        .await
        .unwrap();
    read(&mut db, PROJECT, args).await;
    let (mut times, mut allocated, mut peak) = (Vec::new(), 0, 0);
    for _ in 0..SINGLE_READS {
        let window = AllocWindow::start();
        let started = Instant::now();
        read(&mut db, PROJECT, args).await;
        times.push(started.elapsed());
        let (bytes, live) = window.finish();
        allocated += bytes;
        peak = peak.max(live);
    }
    Costs {
        times,
        allocated: allocated / SINGLE_READS,
        peak,
    }
}

/// One concurrent reader: its own connection and the time of each read.
async fn reader(mut db: PgConnection, args: Value) -> Vec<Duration> {
    let mut times = Vec::new();
    for _ in 0..READS_EACH {
        let started = Instant::now();
        read(&mut db, PROJECT, &args).await;
        times.push(started.elapsed());
    }
    times
}

async fn concurrent(f: &Fixture, args: &Value) -> Costs {
    let mut readers = Vec::new();
    for _ in 0..READERS {
        let mut db = PgConnection::connect_with(&f.pool.connect_options())
            .await
            .unwrap();
        read(&mut db, PROJECT, args).await;
        readers.push(db);
    }
    let window = AllocWindow::start();
    let tasks: Vec<_> = readers
        .into_iter()
        .map(|db| tokio::spawn(reader(db, args.clone())))
        .collect();
    let mut times = Vec::new();
    for task in tasks {
        times.extend(task.await.unwrap());
    }
    let (allocated, peak) = window.finish();
    Costs {
        times,
        allocated: allocated / (READERS * READS_EACH),
        peak,
    }
}

#[checklist_test_pg::pg_test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "CL-715 cost measurement; run with --ignored --nocapture"]
async fn compact_read_costs() {
    let f = Fixture::new().await;
    seed_board(&f.pool).await;
    let meter = WireMeter::start(&f.pool.connect_options()).await;
    for (kind, args) in cases() {
        let used = wire(&meter, &args).await;
        let mut one = single(&f, &args).await;
        let mut many = concurrent(&f, &args).await;
        println!(
            "CL715 measure kind={kind} wire_bytes={} statements={} rows={} \
             single_p50_ms={:.2} single_p95_ms={:.2} single_alloc_per_read={} single_peak_live={} \
             conc{READERS}_p50_ms={:.2} conc{READERS}_p95_ms={:.2} conc_alloc_per_read={} conc_peak_live={}",
            used.server_bytes,
            used.statements,
            used.rows,
            p(&mut one.times, 0.5),
            p(&mut one.times, 0.95),
            one.allocated,
            one.peak,
            p(&mut many.times, 0.5),
            p(&mut many.times, 0.95),
            many.allocated,
            many.peak,
        );
    }
}
