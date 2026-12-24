//! Pass 39 CL-724 integration, bounds, mixed-version, and concurrent benchmark suite:
//! "Send one internal MCP result representation when both endpoints support it".

use std::{
    alloc::{GlobalAlloc, Layout, System},
    sync::{
        OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
};
use tokio::sync::RwLock;

struct TrackingAlloc;

static LIVE_BYTES: AtomicUsize = AtomicUsize::new(0);
static PEAK_BYTES: AtomicUsize = AtomicUsize::new(0);
static ALLOC_BYTES: AtomicUsize = AtomicUsize::new(0);
static ALLOC_COUNT: AtomicUsize = AtomicUsize::new(0);
static BENCH_GATE: OnceLock<RwLock<()>> = OnceLock::new();

#[global_allocator]
static ALLOCATOR: TrackingAlloc = TrackingAlloc;

unsafe impl GlobalAlloc for TrackingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            let size = layout.size();
            ALLOC_BYTES.fetch_add(size, Ordering::Relaxed);
            ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
            let live = LIVE_BYTES.fetch_add(size, Ordering::Relaxed) + size;
            PEAK_BYTES.fetch_max(live, Ordering::Relaxed);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE_BYTES.fetch_sub(layout.size(), Ordering::Relaxed);
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let next = unsafe { System.realloc(ptr, layout, new_size) };
        if next.is_null() {
            return next;
        }
        let old = layout.size();
        ALLOC_BYTES.fetch_add(new_size, Ordering::Relaxed);
        ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
        if new_size >= old {
            let delta = new_size - old;
            let live = LIVE_BYTES.fetch_add(delta, Ordering::Relaxed) + delta;
            PEAK_BYTES.fetch_max(live, Ordering::Relaxed);
        } else {
            LIVE_BYTES.fetch_sub(old - new_size, Ordering::Relaxed);
        }
        next
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct AllocStats {
    pub(crate) peak_delta_bytes: usize,
    pub(crate) total_alloc_bytes: usize,
    pub(crate) alloc_count: usize,
}

pub(crate) fn bench_gate() -> &'static RwLock<()> {
    BENCH_GATE.get_or_init(|| RwLock::new(()))
}

pub(crate) struct AllocScope {
    base_live: usize,
    base_alloc: usize,
    base_count: usize,
}

impl AllocScope {
    pub(crate) fn start() -> Self {
        let base_live = LIVE_BYTES.load(Ordering::SeqCst);
        PEAK_BYTES.store(base_live, Ordering::SeqCst);
        Self {
            base_live,
            base_alloc: ALLOC_BYTES.load(Ordering::SeqCst),
            base_count: ALLOC_COUNT.load(Ordering::SeqCst),
        }
    }

    pub(crate) fn finish(self) -> AllocStats {
        let peak = PEAK_BYTES.load(Ordering::SeqCst);
        AllocStats {
            peak_delta_bytes: peak.saturating_sub(self.base_live),
            total_alloc_bytes: ALLOC_BYTES
                .load(Ordering::SeqCst)
                .saturating_sub(self.base_alloc),
            alloc_count: ALLOC_COUNT
                .load(Ordering::SeqCst)
                .saturating_sub(self.base_count),
        }
    }
}

#[path = "pass39_cl724/benchmark.rs"]
mod benchmark;
#[path = "pass39_cl724/harness.rs"]
mod harness;
#[path = "identity/fixtures.rs"]
pub mod identity_fixture;
#[path = "pass39_cl724/limits_and_backpressure.rs"]
mod limits_and_backpressure;
#[path = "pass39_cl724/negotiation_and_parity.rs"]
mod negotiation_and_parity;
#[path = "pass39_cl724/pg_e2e.rs"]
mod pg_e2e;
