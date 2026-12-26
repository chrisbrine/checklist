//! Controllable admission gate, DB-lock-inspecting edge wrapper, and event recorder
//! for `CL-747` runner integration tests.

use std::sync::{
    Mutex,
    atomic::{AtomicUsize, Ordering},
};

use checklist_integration_edge::{
    EdgeClientError, EdgeExecuteRequest, EdgeExecuteResponse, IntegrationEdgeClient,
};
use checklist_integration_runner::{
    CheckRunEvent, CheckRunEventSink, EdgeExecutor, RunnerFuture, WriteAdmissionGate,
    WriteAdmissionStatus,
};
use sqlx::PgPool;

/// Controllable `WriteAdmissionGate` for deterministic wait/resume tests.
pub(crate) struct ToggleAdmissionGate {
    status: Mutex<WriteAdmissionStatus>,
    probes: AtomicUsize,
}

impl ToggleAdmissionGate {
    pub(crate) fn open() -> Self {
        Self {
            status: Mutex::new(WriteAdmissionStatus::Open),
            probes: AtomicUsize::new(0),
        }
    }

    pub(crate) fn set(&self, next: WriteAdmissionStatus) {
        *self.status.lock().expect("lock gate") = next;
    }

    pub(crate) fn probe_count(&self) -> usize {
        self.probes.load(Ordering::Acquire)
    }
}

impl WriteAdmissionGate for ToggleAdmissionGate {
    fn check_admission(&self) -> RunnerFuture<'_, WriteAdmissionStatus> {
        self.probes.fetch_add(1, Ordering::AcqRel);
        let current = *self.status.lock().expect("lock gate");
        Box::pin(async move { current })
    }
}

/// Edge wrapper that queries `pg_locks` on every outbound HTTP call to prove
/// ZERO database relation/advisory locks are held during network I/O (§3.3 #2).
pub(crate) struct LockInspectingEdge {
    inner: IntegrationEdgeClient,
    pool: PgPool,
    calls: AtomicUsize,
    max_observed_locks: AtomicUsize,
}

impl LockInspectingEdge {
    pub(crate) fn new(inner: IntegrationEdgeClient, pool: PgPool) -> Self {
        Self {
            inner,
            pool,
            calls: AtomicUsize::new(0),
            max_observed_locks: AtomicUsize::new(0),
        }
    }

    pub(crate) fn call_count(&self) -> usize {
        self.calls.load(Ordering::Acquire)
    }

    pub(crate) fn max_observed_locks(&self) -> usize {
        self.max_observed_locks.load(Ordering::Acquire)
    }
}

impl EdgeExecutor for LockInspectingEdge {
    fn execute<'a>(
        &'a self,
        request: &'a EdgeExecuteRequest,
    ) -> RunnerFuture<'a, Result<EdgeExecuteResponse, EdgeClientError>> {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::AcqRel);
            let held: i64 = sqlx::query_scalar(
                "SELECT count(*)::bigint
                 FROM pg_locks l
                 LEFT JOIN pg_class c ON c.oid = l.relation
                 LEFT JOIN pg_namespace n ON n.oid = c.relnamespace
                 WHERE l.database = (SELECT oid FROM pg_database WHERE datname = current_database())
                   AND l.pid <> pg_backend_pid()
                   AND l.granted
                   AND ((l.locktype = 'relation' AND n.nspname = 'checklist'
                         AND l.mode IN ('RowExclusiveLock','ShareRowExclusiveLock','ExclusiveLock','AccessExclusiveLock'))
                        OR l.locktype = 'advisory')",
            )
            .fetch_one(&self.pool)
            .await
            .expect("query pg_locks during network call");
            let held_usize = usize::try_from(held).unwrap_or(usize::MAX);
            self.max_observed_locks
                .fetch_max(held_usize, Ordering::AcqRel);
            self.inner.execute(request).await
        })
    }
}

#[derive(Default)]
pub(crate) struct EventRecorder {
    events: Mutex<Vec<CheckRunEvent>>,
}

impl EventRecorder {
    pub(crate) fn snapshot(&self) -> Vec<CheckRunEvent> {
        self.events.lock().expect("lock events").clone()
    }
}

impl CheckRunEventSink for EventRecorder {
    fn on_event(&self, event: CheckRunEvent) {
        self.events.lock().expect("lock events").push(event);
    }
}
