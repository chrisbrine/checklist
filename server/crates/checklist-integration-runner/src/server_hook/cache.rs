//! Process-wide runtime cache and environment bootstrap for `IntegrationRuntime`.

use std::future::Future;
use std::sync::{Arc, Mutex, OnceLock};

use checklist_integration_activity::{PgDetailsSnapshotStore, SnapshotAttachmentStore};
use checklist_integration_core::IntegrationProviderRegistry;
use checklist_integration_edge::IntegrationEdgeClient;
use checklist_integration_intake::{AttachmentStager, MemoryAttachmentStager};
use checklist_store_core::{Identity, Primary};
use checklist_store_integrations::IntegrationStore;
use tokio::task::JoinHandle;

use crate::snapshot_store::{RuntimeHooks, load_runtime_hooks};

use super::IntegrationRuntime;

/// Single-flight, abort-on-drop write-back supervisor bound to a primary maintenance loop.
#[derive(Default)]
pub struct WritebackSupervisor {
    in_flight: Option<JoinHandle<()>>,
}

impl WritebackSupervisor {
    pub fn try_spawn(&mut self, task: impl Future<Output = ()> + Send + 'static) -> bool {
        if self.in_flight.as_ref().is_some_and(|h| !h.is_finished()) {
            return false;
        }
        self.in_flight = Some(tokio::spawn(task));
        true
    }
}

impl Drop for WritebackSupervisor {
    fn drop(&mut self) {
        if let Some(handle) = self.in_flight.take() {
            handle.abort();
        }
    }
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

pub(super) fn resolve_stores(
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

#[cfg(test)]
mod tests {
    use super::WritebackSupervisor;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    use tokio::sync::Notify;

    struct DropFlag(Arc<AtomicBool>);

    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }

    async fn park_until_aborted(started: Arc<Notify>, dropped: Arc<AtomicBool>) {
        let _flag = DropFlag(dropped);
        started.notify_one();
        std::future::pending::<()>().await;
    }

    async fn noop_drain() {}

    #[tokio::test]
    async fn supervisor_is_single_flight_and_aborts_on_drop() {
        let started = Arc::new(Notify::new());
        let dropped = Arc::new(AtomicBool::new(false));
        let mut sup = WritebackSupervisor::default();
        let first = park_until_aborted(Arc::clone(&started), Arc::clone(&dropped));
        assert!(sup.try_spawn(first));
        started.notified().await;
        assert!(
            !sup.try_spawn(noop_drain()),
            "second overlapping drain must be suppressed while in-flight"
        );
        drop(sup);
        tokio::task::yield_now().await;
        assert!(
            dropped.load(Ordering::Acquire),
            "dropping supervisor must abort in-flight write-back task"
        );
    }
}
