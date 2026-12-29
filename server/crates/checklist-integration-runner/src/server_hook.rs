//! Thin server runtime bootstrap and on-access integration execution hook
//! (`docs/external-integrations.md` §3.1, §8.2; `CL-1030`).

mod cache;
mod config;
mod tick;
mod trigger;

use std::collections::HashSet;
use std::sync::{Arc, Mutex, atomic::AtomicBool};

use checklist_integration_activity::IntegrationActivityService;
use checklist_integration_core::IntegrationProviderRegistry;
use checklist_integration_edge::{IntegrationEdgeClient, integration_store_rotation};
use checklist_integration_intake::{EdgeClientFetcher, IntegrationIntakeService};
use checklist_store_core::{Identity, Primary};
use checklist_store_integrations::{
    IntegrationStore, ORPHAN_RUNNING_STALE_SECONDS, mark_integration_work_pending,
};
use time::{Duration, OffsetDateTime};

use crate::admission::PrimaryWriteAdmissionGate;
use crate::composite::CompositeLinkProcessor;
use crate::error::RunnerError;
use crate::event_sink::PgIntegrationEventSink;
use crate::runner::IntegrationCheckRunner;
use crate::snapshot_store::{DynSnapshotStore, RuntimeHooks, load_runtime_hooks};
use cache::resolve_stores;
use config::{IntegrationRuntimeConfig, build_edge_client};

pub use crate::snapshot_store::configure_runtime_hooks;
pub use cache::{runtime_for_store, spawn_check_run_for_store};
pub use config::{ENV_EDGE_CA_FILE, ENV_EDGE_SECRET_FILE, ENV_EDGE_URL};
pub use tick::{MaintenanceTickReport, run_access_pass};
pub use trigger::{AccessPassRunner, OnAccessTrigger, is_excluded_access_path};

/// Composed runtime holding the check runner, admission gate, and edge client.
pub struct IntegrationRuntime {
    primary_id: Identity,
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
    primary_id: Identity,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        let mut guard = self
            .in_flight
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.remove(&self.run_id);
        drop(guard);
        // Recompute the next automatic check deadline on the next client access once this run finishes.
        mark_integration_work_pending(self.primary_id);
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
        let edge_client = edge_client
            .with_rotation_store(integration_store_rotation!(IntegrationStore, store.clone()));
        let primary_id = primary.identity();
        let admission = Arc::new(PrimaryWriteAdmissionGate::new(
            Arc::clone(&primary),
            quiescing,
        ));
        let fetcher = Arc::new(EdgeClientFetcher::new(edge_client.clone()));
        let (stager, snapshots) =
            resolve_stores(Arc::clone(&primary), load_runtime_hooks(primary_id));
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
            primary_id,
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
            primary_id: self.primary_id,
        };
        spawn_runner_task(Arc::clone(&self.runner), run_id, release);
        true
    }

    pub(super) async fn run_maintenance_snapshot(
        &self,
    ) -> Result<
        checklist_store_integrations::MaintenanceSnapshot,
        checklist_store_integrations::IntegrationStoreError,
    > {
        // Gate immediate (stale_before = None) reclaim on `runner.run_lane` so no concurrent
        // `execute_run` can transition a live run to `running` while reclaim waits on
        // `CHECK_RUN_ADMISSION_LOCK`.
        if let Some(_lane_guard) = self.runner.try_lock_run_lane() {
            self.store.run_maintenance_snapshot(&[], None).await
        } else {
            let active_ids = self.active_in_process_run_ids();
            let stale_before =
                OffsetDateTime::now_utc() - Duration::seconds(ORPHAN_RUNNING_STALE_SECONDS);
            self.store
                .run_maintenance_snapshot(&active_ids, Some(stale_before))
                .await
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
