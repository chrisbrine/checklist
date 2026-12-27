//! Runtime dynamic snapshot wrapper and host-injected hooks (`quiescing`, managed
//! S3/PG attachment stager, and snapshot attachment store) for `IntegrationRuntime`.

use std::sync::{Arc, Mutex, OnceLock, atomic::AtomicBool};

use checklist_integration_activity::{
    ActivityError, SnapshotAttachmentStore, SnapshotFuture, SnapshotWriteRequest,
    StoredSnapshotAttachment,
};
use checklist_integration_intake::AttachmentStager;
use checklist_store_core::Identity;

/// Dynamic wrapper allowing `IntegrationActivityService<DynSnapshotStore>` to hold
/// any `Arc<dyn SnapshotAttachmentStore>` (S3+PG or `PgDetailsSnapshotStore`).
#[derive(Clone)]
pub(crate) struct DynSnapshotStore(Arc<dyn SnapshotAttachmentStore>);

impl DynSnapshotStore {
    pub(crate) fn new(inner: Arc<dyn SnapshotAttachmentStore>) -> Self {
        Self(inner)
    }
}

impl SnapshotAttachmentStore for DynSnapshotStore {
    fn load_snapshot<'a>(
        &'a self,
        project_id: &'a str,
        task_id: &'a str,
        attachment_id: &'a str,
    ) -> SnapshotFuture<'a, Result<Option<Vec<u8>>, ActivityError>> {
        self.0.load_snapshot(project_id, task_id, attachment_id)
    }

    fn save_snapshot<'a>(
        &'a self,
        request: SnapshotWriteRequest,
    ) -> SnapshotFuture<'a, Result<StoredSnapshotAttachment, ActivityError>> {
        self.0.save_snapshot(request)
    }
}

#[derive(Clone)]
pub(crate) struct RuntimeHooks {
    pub(crate) quiescing: Arc<AtomicBool>,
    pub(crate) stager: Option<Arc<dyn AttachmentStager>>,
    pub(crate) snapshots: Option<Arc<dyn SnapshotAttachmentStore>>,
}

type HooksSlot = Option<(Identity, RuntimeHooks)>;

fn hooks_cell() -> &'static Mutex<HooksSlot> {
    static HOOKS: OnceLock<Mutex<HooksSlot>> = OnceLock::new();
    HOOKS.get_or_init(|| Mutex::new(None))
}

/// Register the server's live `quiescing` shutdown flag and optional managed S3+PG
/// attachment/snapshot stores for `primary_id` before background ticks or routes run.
pub fn configure_runtime_hooks(
    primary_id: Identity,
    quiescing: Arc<AtomicBool>,
    stager: Option<Arc<dyn AttachmentStager>>,
    snapshots: Option<Arc<dyn SnapshotAttachmentStore>>,
) {
    let mut guard = hooks_cell().lock().unwrap_or_else(|p| p.into_inner());
    *guard = Some((
        primary_id,
        RuntimeHooks {
            quiescing,
            stager,
            snapshots,
        },
    ));
}

pub(crate) fn load_runtime_hooks(primary_id: Identity) -> Option<RuntimeHooks> {
    let guard = hooks_cell().lock().unwrap_or_else(|p| p.into_inner());
    guard
        .as_ref()
        .filter(|(id, _)| *id == primary_id)
        .map(|(_, hooks)| hooks.clone())
}
