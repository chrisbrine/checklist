//! Thin Garage S3 backend adapter and shutdown quiescence wiring (`CL-747`, `CL-750`).
use super::integration_trigger::{AccessIntegrationTrigger, new_trigger};
use checklist_api_registry::registry::ObjectServices;
use checklist_integration_runner::{
    ManagedObjectBackend, ObjectBackendFuture, build_managed_stores, configure_runtime_hooks,
};
use checklist_object_operations::backend::{Error as ObjErr, Locator, Maintenance, ObjectProof};
use checklist_store_runtime::Store;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use tokio::{sync::watch, task::JoinHandle};
pub(super) fn wire(
    store: &Arc<Store>,
    objects: &Option<ObjectServices>,
    mut shutdown: watch::Receiver<bool>,
) -> (AccessIntegrationTrigger, JoinHandle<()>) {
    let trigger = new_trigger(Arc::clone(store));
    let quiescing = Arc::new(AtomicBool::new(*shutdown.borrow()));
    let (st, sn) = objects.as_ref().map_or((None, None), |o| {
        let (a, b) = build_managed_stores(
            store.primary(),
            Arc::new(Backend(Arc::clone(&o.maintenance))),
        );
        (Some(a), Some(b))
    });
    configure_runtime_hooks(store.primary().identity(), Arc::clone(&quiescing), st, sn);
    let stop_trigger = trigger.clone();
    let handle = tokio::spawn(async move {
        if *shutdown.borrow() || shutdown.changed().await.is_ok() {
            quiescing.store(true, Ordering::Release);
            stop_trigger.stop();
        }
    });
    (trigger, handle)
}
struct Backend(Arc<Maintenance>);
impl ManagedObjectBackend for Backend {
    fn managed_bucket(&self) -> &str {
        self.0.managed_bucket()
    }
    fn put_managed_final<'a>(
        &'a self,
        bucket: &'a str,
        key: &'a str,
        sha256: [u8; 32],
        bytes: Vec<u8>,
    ) -> ObjectBackendFuture<'a, Result<(), String>> {
        let (bucket, key) = (bucket.to_owned(), key.to_owned());
        Box::pin(async move {
            let loc = Locator::new(&bucket, &key).map_err(|e| e.to_string())?;
            let proof = ObjectProof {
                bytes: bytes.len() as u64,
                sha256,
            };
            self.0
                .put_managed_final(&loc, &proof, &bytes)
                .await
                .map_err(|e| e.to_string())
        })
    }
    fn read_managed_bytes<'a>(
        &'a self,
        bucket: &'a str,
        key: &'a str,
        size: u64,
        limit: usize,
    ) -> ObjectBackendFuture<'a, Result<Option<Vec<u8>>, String>> {
        let (bucket, key) = (bucket.to_owned(), key.to_owned());
        Box::pin(async move {
            let loc = Locator::new(&bucket, &key).map_err(|e| e.to_string())?;
            match self.0.read_prefix(&loc, size, limit).await {
                Ok(b) => Ok(Some(b)),
                Err(ObjErr::Missing) => Ok(None),
                Err(e) => Err(e.to_string()),
            }
        })
    }
}
