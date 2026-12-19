//! CL-715 process allocation meter for the `large_board` target: the system allocator
//! with atomic counters for allocated bytes, live bytes and the peak live bytes since the
//! last reset.
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

struct CountingAllocator;

static ALLOCATED: AtomicUsize = AtomicUsize::new(0);
static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

#[global_allocator]
static COUNTING: CountingAllocator = CountingAllocator;

// SAFETY: allocation and deallocation forward unchanged layouts to the system allocator.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller upholds the layout requirements.
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            ALLOCATED.fetch_add(layout.size(), Ordering::Relaxed);
            let live = LIVE.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
            PEAK.fetch_max(live, Ordering::Relaxed);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
        // SAFETY: the caller passes the pointer and layout that `alloc` returned.
        unsafe { System.dealloc(ptr, layout) };
    }
}

/// One measuring window: bytes allocated in it and the peak live bytes above its start.
#[derive(Clone, Copy)]
pub(crate) struct AllocWindow {
    allocated: usize,
    live: usize,
}

impl AllocWindow {
    pub(crate) fn start() -> Self {
        let live = LIVE.load(Ordering::SeqCst);
        PEAK.store(live, Ordering::SeqCst);
        Self {
            allocated: ALLOCATED.load(Ordering::SeqCst),
            live,
        }
    }

    /// (bytes allocated since the start, peak live bytes above the start).
    pub(crate) fn finish(self) -> (usize, usize) {
        let allocated = ALLOCATED.load(Ordering::SeqCst) - self.allocated;
        let peak = PEAK.load(Ordering::SeqCst).saturating_sub(self.live);
        (allocated, peak)
    }
}
