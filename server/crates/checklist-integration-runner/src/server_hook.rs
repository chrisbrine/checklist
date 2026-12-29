//! Thin server runtime bootstrap and 30-second maintenance-loop hook
//! (`docs/external-integrations.md` §3.1, §8.2).

mod cache;
mod config;

use std::collections::HashSet;
use std::sync::{Arc, Mutex, atomic::AtomicBool};

use checklist_integration_activity::IntegrationActivityService;
use checklist_integration_core::IntegrationProviderRegistry;
use checklist_integration_edge::IntegrationEdgeClient;
use checklist_integration_intake::{EdgeClientFetcher, IntegrationIntakeService};
use checklist_store_core::Primary;
use checklist_store_integrations::{CheckRunState, IntegrationStore, ORPHAN_RUNNING_STALE_SECONDS};
use time::{Duration, OffsetDateTime};

use crate::admission::PrimaryWriteAdmissionGate;
use crate::composite::CompositeLinkProcessor;
use crate::error::RunnerError;
use crate::event_sink::PgIntegrationEventSink;
use crate::runner::IntegrationCheckRunner;
use crate::schedule::{ScheduledCheckOutcome, maybe_enqueue_scheduled_global_check};
use crate::snapshot_store::{DynSnapshotStore, RuntimeHooks, load_runtime_hooks};
use cache::resolve_stores;
use config::{IntegrationRuntimeConfig, build_edge_client};

pub use crate::snapshot_store::configure_runtime_hooks;
pub use cache::{
    WritebackSupervisor, runtime_for_store, spawn_check_run_for_store, tick_for_store,
};
pub use config::{ENV_EDGE_CA_FILE, ENV_EDGE_SECRET_FILE, ENV_EDGE_URL};

/// Composed background runtime holding the check runner, admission gate, and edge client.
pub struct IntegrationRuntime {
    store: IntegrationStore,
    edge_client: IntegrationEdgeClient,
    admission: Arc<PrimaryWriteAdmissionGate>,
    runner: Arc<IntegrationCheckRunner>,
    registry: Arc<IntegrationProviderRegistry>,
    in_flight: Arc<Mutex<HashSet<String>>>,
}

struct InFlightGuard {
    in_flight: Arc<Mutex<HashSet<String>>>,
    run_id: String,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        let mut guard = self
            .in_flight
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.remove(&self.run_id);
    }
}

impl IntegrationRuntime {
    /// Build a runtime from optional environment configuration (`Ok(None)` when disabled).
    fn try_from_env(
        primary: Arc<Primary>,
        store: IntegrationStore,
        hooks: Option<RuntimeHooks>,
        registry: Arc<IntegrationProviderRegistry>,
    ) -> Result<Option<Self>, RunnerError> {
        let Some(cfg) = IntegrationRuntimeConfig::from_env()? else {
            return Ok(None);
        };
        let edge_client = build_edge_client(&cfg)?;
        let quiescing = hooks
            .map(|h| h.quiescing)
            .unwrap_or_else(|| Arc::new(AtomicBool::new(false)));
        Ok(Some(Self::from_edge_client(
            primary,
            store,
            quiescing,
            registry,
            edge_client,
        )))
    }

    /// Build a runtime from an already-constructed `IntegrationEdgeClient`, using any
    /// managed S3+PG stores registered via `configure_runtime_hooks` or falling back to
    /// the safe shared-memory attachment & snapshot stores.
    pub fn from_edge_client(
        primary: Arc<Primary>,
        store: IntegrationStore,
        quiescing: Arc<AtomicBool>,
        registry: Arc<IntegrationProviderRegistry>,
        edge_client: IntegrationEdgeClient,
    ) -> Self {
        let admission = Arc::new(PrimaryWriteAdmissionGate::new(
            Arc::clone(&primary),
            quiescing,
        ));
        let fetcher = Arc::new(EdgeClientFetcher::new(edge_client.clone()));
        let (stager, snapshots) =
            resolve_stores(Arc::clone(&primary), load_runtime_hooks(primary.identity()));
        let intake = IntegrationIntakeService::new(
            Arc::clone(&primary),
            Arc::clone(&registry),
            fetcher,
            stager,
        );
        let activity = IntegrationActivityService::new(
            Arc::clone(&primary),
            Arc::new(DynSnapshotStore::new(snapshots)),
        );
        let event_sink = Arc::new(PgIntegrationEventSink::new(Arc::clone(&primary)));
        let processor = Arc::new(CompositeLinkProcessor::new(
            primary,
            store.clone(),
            Arc::clone(&registry),
            intake,
            activity,
        ));
        let runner = Arc::new(
            IntegrationCheckRunner::new(
                store.clone(),
                Arc::new(edge_client.clone()),
                admission.clone(),
                processor,
            )
            .with_event_sink(event_sink),
        );
        Self {
            store,
            edge_client,
            admission,
            runner,
            registry,
            in_flight: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    /// Access the dedicated `IntegrationStore`.
    pub fn store(&self) -> &IntegrationStore {
        &self.store
    }

    /// Clone the authenticated private `IntegrationEdgeClient`.
    pub fn edge_client(&self) -> IntegrationEdgeClient {
        self.edge_client.clone()
    }

    /// Access the compiled provider registry.
    pub fn registry(&self) -> Arc<IntegrationProviderRegistry> {
        Arc::clone(&self.registry)
    }

    /// Access the sequential `IntegrationCheckRunner`.
    pub fn runner(&self) -> Arc<IntegrationCheckRunner> {
        Arc::clone(&self.runner)
    }

    /// Spawn sequential execution of `run_id` if it is not already tracked in-flight.
    ///
    /// Returns `true` if a new background task was spawned, or `false` if `run_id`
    /// is already running/queued in this process (preventing duplicate spawns).
    pub fn spawn_check_run(&self, run_id: String) -> bool {
        let mut guard = self
            .in_flight
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !guard.insert(run_id.clone()) {
            return false;
        }
        drop(guard);
        let release = InFlightGuard {
            in_flight: Arc::clone(&self.in_flight),
            run_id: run_id.clone(),
        };
        spawn_runner_task(Arc::clone(&self.runner), run_id, release);
        true
    }

    /// Execute one non-blocking 30-second maintenance turn: pick up any queued on-demand
    /// runs, enqueue an automatic global check when due, and spawn sequential execution
    /// asynchronously (§3.1–§3.2).
    pub async fn maintenance_tick(&self) {
        self.drain_queued_runs().await;
        let outcome = maybe_enqueue_scheduled_global_check(
            &self.store,
            self.admission.as_ref(),
            OffsetDateTime::now_utc(),
        )
        .await;
        match outcome {
            Ok(ScheduledCheckOutcome::Enqueued(run)) => {
                self.spawn_check_run(run.id);
            }
            Ok(ScheduledCheckOutcome::Skipped(_)) => {}
            Err(err) => log_schedule_refusal(&err),
        }
    }

    fn active_in_process_run_ids(&self) -> Vec<String> {
        let mut ids: HashSet<String> = self
            .in_flight
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        if let Some(active) = self.runner.active_run_id() {
            ids.insert(active);
        }
        ids.into_iter().collect()
    }

    async fn drain_queued_runs(&self) {
        self.reconcile_and_reclaim_runs().await;
        let active = match self.store.list_active_check_runs().await {
            Ok(runs) => runs,
            Err(err) => {
                warn_refusal("active integration check scan", err.code());
                return;
            }
        };
        for run in active
            .into_iter()
            .filter(|r| matches!(r.state, CheckRunState::Queued | CheckRunState::Waiting))
        {
            self.spawn_check_run(run.id);
        }
    }

    async fn reconcile_and_reclaim_runs(&self) {
        // Reclaim orphaned Running runs FIRST so unattached observers never join a dead run.
        self.reclaim_orphaned_runs().await;
        if let Err(err) = self.store.reconcile_unattached_check_observers().await {
            warn_refusal(
                "unattached integration check observer reconciliation",
                err.code(),
            );
        }
    }

    async fn reclaim_orphaned_runs(&self) {
        // Gate immediate (stale_before = None) reclaim on `runner.run_lane` so no concurrent
        // `execute_run` can transition a live run to `running` while reclaim waits on
        // `CHECK_RUN_ADMISSION_LOCK`. When the lane is busy, only reclaim runs older than
        // `ORPHAN_RUNNING_STALE_SECONDS` excluding active in-process runs.
        let res = if let Some(_lane_guard) = self.runner.try_lock_run_lane() {
            self.store.reclaim_orphaned_running_runs(&[], None).await
        } else {
            let active_ids = self.active_in_process_run_ids();
            let stale_before =
                OffsetDateTime::now_utc() - Duration::seconds(ORPHAN_RUNNING_STALE_SECONDS);
            self.store
                .reclaim_orphaned_running_runs(&active_ids, Some(stale_before))
                .await
        };
        match res {
            Ok(reclaimed) if !reclaimed.is_empty() => {
                tracing::warn!(
                    count = reclaimed.len(),
                    "reclaimed orphaned running integration check runs"
                );
            }
            Ok(_) => {}
            Err(err) => warn_refusal("orphaned running integration check reclaim", err.code()),
        }
    }
}

fn warn_refusal(operation: &'static str, code: &str) {
    tracing::warn!(
        operation,
        code,
        "integration check maintenance step refused"
    );
}

fn spawn_runner_task(runner: Arc<IntegrationCheckRunner>, run_id: String, release: InFlightGuard) {
    tokio::spawn(async move {
        let _release = release;
        if let Err(err) = runner.execute_run(&run_id).await {
            tracing::warn!(
                run_id = %run_id,
                code = err.code(),
                "integration check run aborted"
            );
        }
    });
}

fn log_schedule_refusal(err: &RunnerError) {
    tracing::warn!(
        code = err.code(),
        "scheduled integration check evaluation refused"
    );
}
