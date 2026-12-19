//! Counting global allocator wrapper and jemalloc stats reader for workload budgets.

use std::alloc::{GlobalAlloc, Layout};
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(target_os = "linux")]
type InnerAlloc = tikv_jemallocator::Jemalloc;
#[cfg(not(target_os = "linux"))]
type InnerAlloc = std::alloc::System;

#[cfg(target_os = "linux")]
const INNER: InnerAlloc = tikv_jemallocator::Jemalloc;
#[cfg(not(target_os = "linux"))]
const INNER: InnerAlloc = std::alloc::System;

pub(crate) struct CountingAllocator {
    current: AtomicU64,
    process_peak: AtomicU64,
    window_peak: AtomicU64,
    window_alloc_bytes: AtomicU64,
    window_alloc_ops: AtomicU64,
    window_dealloc_ops: AtomicU64,
}

impl CountingAllocator {
    pub(crate) const fn new() -> Self {
        Self {
            current: AtomicU64::new(0),
            process_peak: AtomicU64::new(0),
            window_peak: AtomicU64::new(0),
            window_alloc_bytes: AtomicU64::new(0),
            window_alloc_ops: AtomicU64::new(0),
            window_dealloc_ops: AtomicU64::new(0),
        }
    }

    pub(crate) fn reset_window(&self) {
        let live = self.current.load(Ordering::Relaxed);
        self.window_peak.store(live, Ordering::Relaxed);
        self.window_alloc_bytes.store(0, Ordering::Relaxed);
        self.window_alloc_ops.store(0, Ordering::Relaxed);
        self.window_dealloc_ops.store(0, Ordering::Relaxed);
    }

    pub(crate) fn snapshot(&self) -> AllocatorSnapshot {
        let (jemalloc, jemalloc_unavailable) = read_jemalloc_stats();
        AllocatorSnapshot {
            backend: if cfg!(target_os = "linux") {
                "jemalloc"
            } else {
                "system"
            },
            current_allocated_bytes: self.current.load(Ordering::Relaxed),
            window_peak_allocated_bytes: self.window_peak.load(Ordering::Relaxed),
            process_peak_allocated_bytes: self.process_peak.load(Ordering::Relaxed),
            window_allocated_total_bytes: self.window_alloc_bytes.load(Ordering::Relaxed),
            window_alloc_ops: self.window_alloc_ops.load(Ordering::Relaxed),
            window_dealloc_ops: self.window_dealloc_ops.load(Ordering::Relaxed),
            jemalloc,
            jemalloc_unavailable,
        }
    }

    fn record_alloc(&self, size: usize) {
        let bytes = size as u64;
        let next = self.current.fetch_add(bytes, Ordering::Relaxed) + bytes;
        self.process_peak.fetch_max(next, Ordering::Relaxed);
        self.window_peak.fetch_max(next, Ordering::Relaxed);
        self.window_alloc_bytes.fetch_add(bytes, Ordering::Relaxed);
        self.window_alloc_ops.fetch_add(1, Ordering::Relaxed);
    }

    fn record_dealloc(&self, size: usize) {
        let bytes = size as u64;
        let _ = self
            .current
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |cur| {
                Some(cur.saturating_sub(bytes))
            });
        self.window_dealloc_ops.fetch_add(1, Ordering::Relaxed);
    }
}

unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: delegates directly to the backing global allocator.
        let ptr = unsafe { INNER.alloc(layout) };
        if !ptr.is_null() {
            self.record_alloc(layout.size());
        }
        ptr
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: delegates directly to the backing global allocator.
        let ptr = unsafe { INNER.alloc_zeroed(layout) };
        if !ptr.is_null() {
            self.record_alloc(layout.size());
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        self.record_dealloc(layout.size());
        // SAFETY: caller upholds GlobalAlloc::dealloc preconditions.
        unsafe { INNER.dealloc(ptr, layout) };
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: caller upholds GlobalAlloc::realloc preconditions.
        let next = unsafe { INNER.realloc(ptr, layout, new_size) };
        if next.is_null() {
            return next;
        }
        if new_size >= layout.size() {
            self.record_alloc(new_size - layout.size());
        } else {
            self.record_dealloc(layout.size() - new_size);
        }
        next
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct JemallocStats {
    pub(crate) allocated_bytes: u64,
    pub(crate) active_bytes: u64,
    pub(crate) resident_bytes: u64,
    pub(crate) mapped_bytes: u64,
    pub(crate) retained_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AllocatorSnapshot {
    pub(crate) backend: &'static str,
    pub(crate) current_allocated_bytes: u64,
    pub(crate) window_peak_allocated_bytes: u64,
    pub(crate) process_peak_allocated_bytes: u64,
    pub(crate) window_allocated_total_bytes: u64,
    pub(crate) window_alloc_ops: u64,
    pub(crate) window_dealloc_ops: u64,
    pub(crate) jemalloc: Option<JemallocStats>,
    pub(crate) jemalloc_unavailable: Option<&'static str>,
}

#[cfg(target_os = "linux")]
fn read_jemalloc_stats() -> (Option<JemallocStats>, Option<&'static str>) {
    use std::ffi::{c_char, c_int, c_void};
    unsafe extern "C" {
        fn _rjem_mallctl(
            name: *const c_char,
            oldp: *mut c_void,
            oldlenp: *mut usize,
            newp: *mut c_void,
            newlen: usize,
        ) -> c_int;
    }

    let mut epoch: u64 = 1;
    let mut epoch_len = std::mem::size_of::<u64>();
    // SAFETY: valid C string and properly sized stack buffers for jemalloc epoch refresh.
    let rc = unsafe {
        _rjem_mallctl(
            c"epoch".as_ptr(),
            (&raw mut epoch).cast(),
            &raw mut epoch_len,
            (&raw mut epoch).cast(),
            std::mem::size_of::<u64>(),
        )
    };
    if rc != 0 {
        return (None, Some("jemalloc_mallctl_error"));
    }
    let read_stat = |name: &std::ffi::CStr| -> Option<u64> {
        let mut value: usize = 0;
        let mut len = std::mem::size_of::<usize>();
        // SAFETY: read-only jemalloc stat query into a stack usize.
        let status = unsafe {
            _rjem_mallctl(
                name.as_ptr(),
                (&raw mut value).cast(),
                &raw mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        (status == 0).then_some(value as u64)
    };
    let Some(allocated_bytes) = read_stat(c"stats.allocated") else {
        return (None, Some("jemalloc_stats_disabled"));
    };
    let stats = JemallocStats {
        allocated_bytes,
        active_bytes: read_stat(c"stats.active").unwrap_or(0),
        resident_bytes: read_stat(c"stats.resident").unwrap_or(0),
        mapped_bytes: read_stat(c"stats.mapped").unwrap_or(0),
        retained_bytes: read_stat(c"stats.retained").unwrap_or(0),
    };
    (Some(stats), None)
}

#[cfg(not(target_os = "linux"))]
fn read_jemalloc_stats() -> (Option<JemallocStats>, Option<&'static str>) {
    (None, Some("non_linux_allocator"))
}
