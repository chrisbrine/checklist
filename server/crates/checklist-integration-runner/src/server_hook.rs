//! Thin server runtime bootstrap and 30-second maintenance-loop hook
//! (`docs/external-integrations.md` §3.1, §8.2).

mod config;

use std::collections::{BTreeSet, HashSet};
use std::sync::{Arc, Mutex, OnceLock, atomic::AtomicBool};

use checklist_integration_activity::{
    IntegrationActivityService, PgDetailsSnapshotStore, SnapshotAttachmentStore,
};
use checklist_integration_core::IntegrationProviderRegistry;
use checklist_integration_edge::IntegrationEdgeClient;
use checklist_integration_intake::{
    AttachmentStager, EdgeClientFetcher, IntegrationIntakeService, MemoryAttachmentStager,
};
use checklist_store_core::{Identity, Primary};
use checklist_store_integrations::{CheckRunScopeKind, CheckRunState, IntegrationStore};
use time::OffsetDateTime;

use crate::admission::PrimaryWriteAdmissionGate;
use crate::composite::CompositeLinkProcessor;
use crate::error::RunnerError;
use crate::event_sink::PgIntegrationEventSink;
use crate::runner::IntegrationCheckRunner;
use crate::schedule::{ScheduledCheckOutcome, maybe_enqueue_scheduled_global_check};
use crate::snapshot_store::{DynSnapshotStore, RuntimeHooks, load_runtime_hooks};
use config::{IntegrationRuntimeConfig, build_edge_client};

pub use crate::snapshot_store::configure_runtime_hooks;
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

    async fn drain_queued_runs(&self) {
        self.spawn_if_queued(CheckRunScopeKind::Global, None).await;
        let links = match self.store.list_active_links().await {
            Ok(links) => links,
            Err(err) => {
                tracing::warn!(code = err.code(), "queued check scan could not list links");
                return;
            }
        };
        let project_ids: BTreeSet<String> = links.into_iter().map(|l| l.project_id).collect();
        for project_id in project_ids {
            self.spawn_if_queued(CheckRunScopeKind::Project, Some(&project_id))
                .await;
        }
    }

    async fn spawn_if_queued(&self, scope_kind: CheckRunScopeKind, project_id: Option<&str>) {
        match self.store.latest_check_run(scope_kind, project_id).await {
            Ok(Some(run))
                if matches!(run.state, CheckRunState::Queued | CheckRunState::Waiting) =>
            {
                self.spawn_check_run(run.id);
            }
            Ok(_) => {}
            Err(err) => {
                tracing::warn!(code = err.code(), "queued integration check lookup refused")
            }
        }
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

fn log_schedule_refusal(err: &RunnerError) {
    tracing::warn!(
        code = err.code(),
        "scheduled integration check evaluation refused"
    );
}

type CachedRuntime = Option<(Identity, Option<Arc<IntegrationRuntime>>)>;

/// Run one non-blocking 30-second maintenance check tick for `store` and return the
/// cached edge client and registry when the integration runtime is enabled.
pub async fn tick_for_store(
    primary: Arc<Primary>,
    store: IntegrationStore,
    registry: Arc<IntegrationProviderRegistry>,
) -> Option<(IntegrationEdgeClient, Arc<IntegrationProviderRegistry>)> {
    let rt = runtime_for_store(primary, store, registry)?;
    rt.maintenance_tick().await;
    Some((rt.edge_client(), rt.registry()))
}

/// Immediately spawn execution of an admitted on-demand check run when the
/// integration runtime is configured for `primary`, deduplicating in-flight runs.
pub fn spawn_check_run_for_store(
    primary: Arc<Primary>,
    store: IntegrationStore,
    registry: Arc<IntegrationProviderRegistry>,
    run_id: String,
) -> bool {
    let Some(rt) = runtime_for_store(primary, store, registry) else {
        return false;
    };
    rt.spawn_check_run(run_id)
}

/// Lazily initialize and cache the optional `IntegrationRuntime` per verified primary
/// identity so `checklist-server`'s 30-second maintenance loop stays ultra-thin.
pub fn runtime_for_store(
    primary: Arc<Primary>,
    store: IntegrationStore,
    registry: Arc<IntegrationProviderRegistry>,
) -> Option<Arc<IntegrationRuntime>> {
    static CACHE: OnceLock<Mutex<CachedRuntime>> = OnceLock::new();
    let identity = primary.identity();
    let mut guard = CACHE
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some((cached_id, runtime)) = guard.as_ref()
        && *cached_id == identity
    {
        return runtime.clone();
    }
    let runtime = init_runtime_from_env(primary, store, registry);
    *guard = Some((identity, runtime.clone()));
    runtime
}

fn resolve_stores(
    primary: Arc<Primary>,
    hooks: Option<RuntimeHooks>,
) -> (Arc<dyn AttachmentStager>, Arc<dyn SnapshotAttachmentStore>) {
    let (opt_stager, opt_snapshots) = hooks.map_or((None, None), |h| (h.stager, h.snapshots));
    let stager: Arc<dyn AttachmentStager> =
        opt_stager.unwrap_or_else(|| Arc::new(MemoryAttachmentStager::new()));
    let snapshots: Arc<dyn SnapshotAttachmentStore> =
        opt_snapshots.unwrap_or_else(|| Arc::new(PgDetailsSnapshotStore::new(primary)));
    (stager, snapshots)
}

fn init_runtime_from_env(
    primary: Arc<Primary>,
    store: IntegrationStore,
    registry: Arc<IntegrationProviderRegistry>,
) -> Option<Arc<IntegrationRuntime>> {
    let hooks = load_runtime_hooks(primary.identity());
    match IntegrationRuntime::try_from_env(primary, store, hooks, registry) {
        Ok(Some(rt)) => Some(Arc::new(rt)),
        Ok(None) => None,
        Err(err) => {
            tracing::warn!(
                code = err.code(),
                "integration edge runtime disabled: {err}"
            );
            None
        }
    }
}
