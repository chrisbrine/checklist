//! Lock-free S3 / Garage operation latency and outcome counters (`CL-1020`).

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

const BUCKETS_MS: [u64; 11] = [5, 10, 25, 50, 100, 250, 500, 1_000, 2_500, 5_000, 10_000];

/// Bounded S3 / Garage operation label.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(usize)]
pub enum S3Op {
    Get = 0,
    Put = 1,
    Head = 2,
    Delete = 3,
    List = 4,
    Copy = 5,
}

impl S3Op {
    pub const COUNT: usize = 6;
    pub const ALL: [Self; Self::COUNT] = [
        Self::Get,
        Self::Put,
        Self::Head,
        Self::Delete,
        Self::List,
        Self::Copy,
    ];

    pub const fn as_str(self) -> &'static str {
        const LABELS: [&str; S3Op::COUNT] = ["get", "put", "head", "delete", "list", "copy"];
        LABELS[self as usize]
    }
}

/// Snapshot of counters and latency buckets for one bounded S3 operation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct S3OpSnapshot {
    pub op: S3Op,
    pub ok: u64,
    pub error: u64,
    pub buckets: [u64; 12],
    pub sum_micros: u64,
}

struct OpSlot {
    ok: AtomicU64,
    error: AtomicU64,
    buckets: [AtomicU64; 12],
    sum_micros: AtomicU64,
}

impl OpSlot {
    const fn new() -> Self {
        Self {
            ok: AtomicU64::new(0),
            error: AtomicU64::new(0),
            buckets: [const { AtomicU64::new(0) }; 12],
            sum_micros: AtomicU64::new(0),
        }
    }
}

static S3_OPS: [OpSlot; S3Op::COUNT] = [const { OpSlot::new() }; S3Op::COUNT];

/// Record one completed S3 / Garage operation outcome and latency.
pub fn record_s3_op(op: S3Op, ok: bool, elapsed: Duration) {
    let slot = &S3_OPS[op as usize];
    if ok {
        slot.ok.fetch_add(1, Ordering::Relaxed);
    } else {
        slot.error.fetch_add(1, Ordering::Relaxed);
    }
    let micros = u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX);
    let idx = BUCKETS_MS
        .iter()
        .position(|ms| micros <= ms.saturating_mul(1_000))
        .unwrap_or(BUCKETS_MS.len());
    slot.buckets[idx].fetch_add(1, Ordering::Relaxed);
    slot.sum_micros.fetch_add(micros, Ordering::Relaxed);
}

pub(crate) async fn timed_s3<T, E>(
    op: S3Op,
    fut: impl std::future::Future<Output = Result<T, E>>,
) -> Result<T, E> {
    let started = std::time::Instant::now();
    let res = fut.await;
    record_s3_op(op, res.is_ok(), started.elapsed());
    res
}

/// Snapshot all bounded S3 / Garage operation counters and latency buckets.
pub fn snapshot_s3_ops() -> [S3OpSnapshot; S3Op::COUNT] {
    S3Op::ALL.map(|op| {
        let slot = &S3_OPS[op as usize];
        let mut buckets = [0_u64; 12];
        for (dst, src) in buckets.iter_mut().zip(&slot.buckets) {
            *dst = src.load(Ordering::Relaxed);
        }
        S3OpSnapshot {
            op,
            ok: slot.ok.load(Ordering::Relaxed),
            error: slot.error.load(Ordering::Relaxed),
            buckets,
            sum_micros: slot.sum_micros.load(Ordering::Relaxed),
        }
    })
}
