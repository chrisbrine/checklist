//! Process-wide runtime cache and environment bootstrap for `IntegrationRuntime`.

use std::sync::{Arc, Mutex, OnceLock};

use checklist_integration_activity::{PgDetailsSnapshotStore, SnapshotAttachmentStore};
use checklist_integration_core::IntegrationProviderRegistry;
use checklist_integration_intake::{AttachmentStager, MemoryAttachmentStager};
use checklist_store_core::{Identity, Primary};
use checklist_store_integrations::IntegrationStore;

use crate::snapshot_store::{RuntimeHooks, load_runtime_hooks};

use super::IntegrationRuntime;

type CachedRuntime = Option<(Identity, Option<Arc<IntegrationRuntime>>)>;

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
/// identity so `checklist-server`'s on-access trigger stays ultra-thin.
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
