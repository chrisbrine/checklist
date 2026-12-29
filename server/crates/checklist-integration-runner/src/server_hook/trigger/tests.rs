//! Unit tests for lock-free fast path, single-flight coalescing, dirty re-run, and stop abort.

use super::super::{IntegrationRuntime, run_access_pass};
use super::*;
use checklist_integration_core::IntegrationProviderRegistry;
use checklist_integration_edge::{BridgeSecret, EdgeClientConfig, IntegrationEdgeClient};
use checklist_store_core::Primary;
use checklist_store_integrations::{IntegrationStore, mark_integration_work_pending};
use sqlx::postgres::PgPoolOptions;
use std::sync::atomic::AtomicUsize;
use std::time::Duration;
use tokio::sync::Notify;
use uuid::Uuid;

fn test_identity() -> Identity {
    Identity {
        server_id: Uuid::new_v4(),
        incarnation: Uuid::new_v4(),
    }
}

struct CountingRunner {
    calls: AtomicUsize,
    next_ms: AtomicI64,
    enter_notify: Notify,
    release_notify: Notify,
    gate_passes: AtomicUsize,
}

impl CountingRunner {
    fn new(next_ms: i64, gate_passes: usize) -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicUsize::new(0),
            next_ms: AtomicI64::new(next_ms),
            enter_notify: Notify::new(),
            release_notify: Notify::new(),
            gate_passes: AtomicUsize::new(gate_passes),
        })
    }

    async fn execute(&self) -> i64 {
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        self.enter_notify.notify_waiters();
        if n < self.gate_passes.load(Ordering::Acquire) {
            self.release_notify.notified().await;
        }
        self.next_ms.load(Ordering::Acquire)
    }
}

impl AccessPassRunner for CountingRunner {
    fn run_pass(&self) -> RunnerFuture<'_, i64> {
        Box::pin(self.execute())
    }
}

struct DropFlag(Arc<AtomicBool>);

impl Drop for DropFlag {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

struct ParkRunner {
    started: Arc<Notify>,
    dropped: Arc<AtomicBool>,
}

impl ParkRunner {
    async fn park(&self) -> i64 {
        let _flag = DropFlag(Arc::clone(&self.dropped));
        self.started.notify_one();
        std::future::pending::<i64>().await
    }
}

impl AccessPassRunner for ParkRunner {
    fn run_pass(&self) -> RunnerFuture<'_, i64> {
        Box::pin(self.park())
    }
}

async fn wait_calls(runner: &CountingRunner, expected: usize) {
    for _ in 0..100 {
        if runner.calls.load(Ordering::SeqCst) >= expected {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!(
        "expected {expected} passes, saw {}",
        runner.calls.load(Ordering::SeqCst)
    );
}

#[tokio::test]
async fn fast_path_skips_until_due_or_dirty_invalidation() {
    let id = test_identity();
    let runner = CountingRunner::new(i64::MAX, 0);
    let trigger = OnAccessTrigger::new(id, Arc::clone(&runner));

    assert!(trigger.on_access());
    wait_calls(&runner, 1).await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(runner.calls.load(Ordering::SeqCst), 1);

    for _ in 0..500 {
        assert!(!trigger.on_access());
    }
    assert_eq!(runner.calls.load(Ordering::SeqCst), 1);

    mark_integration_work_pending(test_identity());
    assert!(!trigger.on_access());

    mark_integration_work_pending(id);
    assert!(trigger.on_access());
    wait_calls(&runner, 2).await;
    trigger.stop();
}

#[tokio::test]
async fn single_flight_coalesces_concurrent_accesses_and_reruns_when_dirty_during_inflight() {
    let id = test_identity();
    let runner = CountingRunner::new(i64::MAX, 1);
    let trigger = OnAccessTrigger::new(id, Arc::clone(&runner));

    assert!(trigger.on_access());
    wait_calls(&runner, 1).await;

    assert!(!trigger.on_access());
    assert!(!trigger.on_access());

    assert!(!trigger.mark_pending_and_on_access());
    runner.release_notify.notify_waiters();
    wait_calls(&runner, 2).await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(runner.calls.load(Ordering::SeqCst), 2);
    assert!(!trigger.on_access());
    trigger.stop();
}

#[tokio::test]
async fn stop_aborts_inflight_pass_and_prevents_future_spawns() {
    let started = Arc::new(Notify::new());
    let dropped = Arc::new(AtomicBool::new(false));
    let trigger = OnAccessTrigger::new(
        test_identity(),
        Arc::new(ParkRunner {
            started: Arc::clone(&started),
            dropped: Arc::clone(&dropped),
        }),
    );
    assert!(trigger.on_access());
    started.notified().await;
    trigger.stop();
    tokio::task::yield_now().await;
    assert!(
        dropped.load(Ordering::Acquire),
        "stop must abort in-flight pass"
    );
    assert!(!trigger.mark_pending_and_on_access());
}

#[tokio::test]
async fn elapsing_next_probe_timestamp_triggers_pass_on_next_access() {
    let id = test_identity();
    let soon = now_epoch_ms() + 50;
    let runner = CountingRunner::new(soon, 0);
    let trigger = OnAccessTrigger::new(id, Arc::clone(&runner));

    assert!(trigger.on_access());
    wait_calls(&runner, 1).await;
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert!(!trigger.on_access());

    runner.next_ms.store(i64::MAX, Ordering::Release);
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert!(trigger.on_access());
    wait_calls(&runner, 2).await;
    trigger.stop();
}

#[tokio::test]
async fn dirty_invalidations_across_pass_two_and_three_never_strand_work() {
    let id = test_identity();
    let runner = CountingRunner::new(i64::MAX, 3);
    let trigger = OnAccessTrigger::new(id, Arc::clone(&runner));

    assert!(trigger.on_access());
    for pass in 1..=3 {
        wait_calls(&runner, pass).await;
        tokio::task::yield_now().await;
        assert!(
            !trigger.mark_pending_and_on_access(),
            "dirty during pass {pass} must coalesce into in-flight task"
        );
        runner.release_notify.notify_one();
    }

    wait_calls(&runner, 4).await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(runner.calls.load(Ordering::SeqCst), 4);
    assert!(
        !trigger.on_access(),
        "fast path must hold once all dirty passes finish"
    );
    trigger.stop();
}

#[tokio::test]
async fn fenced_primary_access_pass_returns_max_without_pool_checkout() {
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect_lazy("postgresql://postgres@127.0.0.1:1/never_connect?sslmode=disable")
        .expect("lazy pool options");
    let primary = Arc::new(Primary::for_verified_primary(pool, test_identity()));
    primary.block();
    let store = IntegrationStore::new(Arc::clone(&primary));
    let secret = BridgeSecret::from_bytes(vec![0x55; 32]).unwrap();
    let edge =
        IntegrationEdgeClient::new(EdgeClientConfig::new("http://127.0.0.1:1", secret)).unwrap();
    let rt = Arc::new(IntegrationRuntime::from_edge_client(
        Arc::clone(&primary),
        store,
        Arc::new(AtomicBool::new(false)),
        Arc::new(IntegrationProviderRegistry::builder().build()),
        edge,
    ));

    let next_ms = run_access_pass(Some(rt), |_| async {
        panic!("drain_writeback must not execute when primary is fenced");
    })
    .await;

    assert_eq!(next_ms, i64::MAX);
    assert_eq!(primary.pool_begin_metrics(), (0, 0, 0));
}
