//! Server-side external integration runner and writeback Prometheus metrics (`CL-1020`).

use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};

use checklist_domain::metrics::{ProviderLabel, write_header, write_sample};

/// Bounded server-side integration work lane kind.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(usize)]
pub enum IntegrationWorkKind {
    Intake = 0,
    Writeback = 1,
}

impl IntegrationWorkKind {
    const COUNT: usize = 2;
    const ALL: [Self; Self::COUNT] = [Self::Intake, Self::Writeback];

    const fn as_str(self) -> &'static str {
        match self {
            Self::Intake => "intake",
            Self::Writeback => "writeback",
        }
    }
}

/// Bounded server-side integration work outcome.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(usize)]
pub enum IntegrationWorkOutcome {
    Ok = 0,
    RateLimited429 = 1,
    Retry = 2,
    Error = 3,
}

impl IntegrationWorkOutcome {
    const COUNT: usize = 4;
    const ALL: [Self; Self::COUNT] = [Self::Ok, Self::RateLimited429, Self::Retry, Self::Error];

    const fn as_str(self) -> &'static str {
        const LABELS: [&str; IntegrationWorkOutcome::COUNT] =
            ["ok", "rate_limited_429", "retry", "error"];
        LABELS[self as usize]
    }
}

struct IntegrationWorkMetrics {
    queue_depth: [AtomicI64; IntegrationWorkKind::COUNT],
    events: [[[AtomicU64; IntegrationWorkOutcome::COUNT]; IntegrationWorkKind::COUNT];
        ProviderLabel::COUNT],
}

const fn empty_kind_events()
-> [[AtomicU64; IntegrationWorkOutcome::COUNT]; IntegrationWorkKind::COUNT] {
    [const { [const { AtomicU64::new(0) }; IntegrationWorkOutcome::COUNT] };
        IntegrationWorkKind::COUNT]
}

impl IntegrationWorkMetrics {
    const fn new() -> Self {
        Self {
            queue_depth: [const { AtomicI64::new(0) }; IntegrationWorkKind::COUNT],
            events: [const { empty_kind_events() }; ProviderLabel::COUNT],
        }
    }
}

static WORK_METRICS: IntegrationWorkMetrics = IntegrationWorkMetrics::new();

/// Set the observed queue depth gauge for `kind` (`intake` or `writeback`).
pub fn set_integration_queue_depth(kind: IntegrationWorkKind, depth: i64) {
    WORK_METRICS.queue_depth[kind as usize].store(depth.max(0), Ordering::Relaxed);
}

/// Adjust the observed queue depth gauge for `kind` by `delta`.
pub fn add_integration_queue_depth(kind: IntegrationWorkKind, delta: i64) {
    WORK_METRICS.queue_depth[kind as usize].fetch_add(delta, Ordering::Relaxed);
}

/// Record one integration runner or writeback outcome by bounded provider and kind.
pub fn record_integration_work(
    provider_id: &str,
    kind: IntegrationWorkKind,
    outcome: IntegrationWorkOutcome,
) {
    let provider = ProviderLabel::from_id(provider_id);
    WORK_METRICS.events[provider as usize][kind as usize][outcome as usize]
        .fetch_add(1, Ordering::Relaxed);
}

/// Append server-side integration queue depth and outcome counters to Prometheus text.
pub fn write_integration_work_metrics(out: &mut String) {
    write_header(
        out,
        "checklist_integration_queue_depth",
        "Active or queued external integration work items by lane kind.",
        "gauge",
    );
    for kind in IntegrationWorkKind::ALL {
        let depth = WORK_METRICS.queue_depth[kind as usize]
            .load(Ordering::Relaxed)
            .max(0);
        write_sample(
            out,
            "checklist_integration_queue_depth",
            &[("kind", kind.as_str())],
            depth,
        );
    }
    write_header(
        out,
        "checklist_integration_events_total",
        "External integration runner and writeback outcomes by bounded provider, kind, and outcome.",
        "counter",
    );
    for provider in ProviderLabel::ALL {
        write_provider_work_events(out, provider);
    }
}

fn write_provider_work_events(out: &mut String, provider: ProviderLabel) {
    for kind in IntegrationWorkKind::ALL {
        write_kind_work_events(out, provider, kind);
    }
}

fn write_kind_work_events(out: &mut String, provider: ProviderLabel, kind: IntegrationWorkKind) {
    for outcome in IntegrationWorkOutcome::ALL {
        let n = WORK_METRICS.events[provider as usize][kind as usize][outcome as usize]
            .load(Ordering::Relaxed);
        if n == 0 {
            continue;
        }
        write_sample(
            out,
            "checklist_integration_events_total",
            &[
                ("provider", provider.as_str()),
                ("kind", kind.as_str()),
                ("outcome", outcome.as_str()),
            ],
            n,
        );
    }
}
