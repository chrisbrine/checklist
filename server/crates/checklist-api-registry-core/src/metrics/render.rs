//! Prometheus text exposition rendering for `checklist-server` (`CL-1020`).

use std::sync::atomic::Ordering;

use checklist_domain::metrics::{write_header, write_histogram_snapshot, write_sample};
use checklist_object_operations::backend::metrics::snapshot_s3_ops;

use super::{REFUSAL_CODES, RefusalSurface, SERVER_ROUTES, ServerMetrics};

/// Optional numeric jemalloc allocator stats included in `/metrics` when profiling is enabled.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct JemallocStats {
    pub allocated_bytes: u64,
    pub active_bytes: u64,
    pub resident_bytes: u64,
    pub mapped_bytes: u64,
    pub profiling_active: bool,
}

impl ServerMetrics {
    pub fn render_prometheus(
        &self,
        health: (u64, u64, u64),
        pool_begin: Option<(u64, u64, u64)>,
        jemalloc: Option<JemallocStats>,
        extra_sections: &str,
    ) -> String {
        let mut out = String::with_capacity(4096);
        write_health_and_pool(&mut out, health, pool_begin);
        self.http
            .write_prometheus(&mut out, "checklist_server", &SERVER_ROUTES);
        self.write_refusals(&mut out);
        self.write_sse(&mut out);
        write_s3_metrics(&mut out);
        if !extra_sections.is_empty() {
            out.push_str(extra_sections);
        }
        if let Some(stats) = jemalloc {
            write_jemalloc_metrics(&mut out, stats);
        }
        out
    }

    fn write_refusals(&self, out: &mut String) {
        write_header(
            out,
            "checklist_refusals_total",
            "MCP and command refusals by surface and bounded canonical refusal code.",
            "counter",
        );
        for surface in RefusalSurface::ALL {
            self.refusals[surface as usize].write_nonzero(
                out,
                "checklist_refusals_total",
                &[("surface", surface.as_str())],
                "code",
                &REFUSAL_CODES,
            );
        }
    }

    fn write_sse(&self, out: &mut String) {
        write_header(
            out,
            "checklist_sse_active_streams",
            "Currently open SSE streams across native, browser, and legacy MCP channels.",
            "gauge",
        );
        write_sample(
            out,
            "checklist_sse_active_streams",
            &[],
            self.sse_active.load(Ordering::Relaxed).max(0),
        );
        write_header(
            out,
            "checklist_sse_events_sent_total",
            "Total SSE event frames written to clients.",
            "counter",
        );
        write_sample(
            out,
            "checklist_sse_events_sent_total",
            &[],
            self.sse_events_sent.load(Ordering::Relaxed),
        );
        write_header(
            out,
            "checklist_sse_lag_total",
            "Total SSE lag, cursor-reset, send-budget stall, and frontier eviction events.",
            "counter",
        );
        write_sample(
            out,
            "checklist_sse_lag_total",
            &[],
            self.sse_lag.load(Ordering::Relaxed),
        );
    }
}

fn write_health_and_pool(
    out: &mut String,
    (live_ok, ready_ok, ready_unavailable): (u64, u64, u64),
    pool_begin: Option<(u64, u64, u64)>,
) {
    write_header(
        out,
        "checklist_health_requests_total",
        "Health probe requests by probe type and outcome.",
        "counter",
    );
    write_sample(
        out,
        "checklist_health_requests_total",
        &[("probe", "live"), ("outcome", "ok")],
        live_ok,
    );
    write_sample(
        out,
        "checklist_health_requests_total",
        &[("probe", "ready"), ("outcome", "ok")],
        ready_ok,
    );
    write_sample(
        out,
        "checklist_health_requests_total",
        &[("probe", "ready"), ("outcome", "unavailable")],
        ready_unavailable,
    );
    let Some((count, total, max)) = pool_begin else {
        return;
    };
    write_header(
        out,
        "checklist_pool_begin_count_total",
        "Total PostgreSQL transaction pool begin calls.",
        "counter",
    );
    write_sample(out, "checklist_pool_begin_count_total", &[], count);
    write_header(
        out,
        "checklist_pool_begin_microseconds_total",
        "Cumulative microseconds spent acquiring PostgreSQL transactions.",
        "counter",
    );
    write_sample(out, "checklist_pool_begin_microseconds_total", &[], total);
    write_header(
        out,
        "checklist_pool_begin_microseconds_max",
        "Maximum observed microseconds acquiring a PostgreSQL transaction.",
        "gauge",
    );
    write_sample(out, "checklist_pool_begin_microseconds_max", &[], max);
}

fn write_s3_metrics(out: &mut String) {
    let snaps = snapshot_s3_ops();
    write_header(
        out,
        "checklist_s3_operations_total",
        "S3 and Garage object operations by bounded operation and outcome.",
        "counter",
    );
    for snap in &snaps {
        let op = snap.op.as_str();
        if snap.ok > 0 {
            write_sample(
                out,
                "checklist_s3_operations_total",
                &[("op", op), ("outcome", "ok")],
                snap.ok,
            );
        }
        if snap.error > 0 {
            write_sample(
                out,
                "checklist_s3_operations_total",
                &[("op", op), ("outcome", "error")],
                snap.error,
            );
        }
    }
    write_header(
        out,
        "checklist_s3_operation_duration_seconds",
        "S3 and Garage object operation latency in seconds by bounded operation.",
        "histogram",
    );
    for snap in &snaps {
        if snap.ok + snap.error > 0 {
            write_histogram_snapshot(
                out,
                "checklist_s3_operation_duration_seconds",
                &[("op", snap.op.as_str())],
                &snap.buckets,
                snap.sum_micros,
            );
        }
    }
}

fn write_jemalloc_metrics(out: &mut String, stats: JemallocStats) {
    let gauges = [
        (
            "checklist_jemalloc_allocated_bytes",
            "Bytes currently allocated by the application via jemalloc.",
            stats.allocated_bytes,
        ),
        (
            "checklist_jemalloc_active_bytes",
            "Bytes in active jemalloc pages.",
            stats.active_bytes,
        ),
        (
            "checklist_jemalloc_resident_bytes",
            "Bytes in physically resident jemalloc pages.",
            stats.resident_bytes,
        ),
        (
            "checklist_jemalloc_mapped_bytes",
            "Bytes in active jemalloc extents mapped by the allocator.",
            stats.mapped_bytes,
        ),
        (
            "checklist_jemalloc_profiling_active",
            "Whether jemalloc heap profiling sampling is currently active (1=active, 0=inactive).",
            u64::from(stats.profiling_active),
        ),
    ];
    for (name, help, val) in gauges {
        write_header(out, name, help, "gauge");
        write_sample(out, name, &[], val);
    }
}
