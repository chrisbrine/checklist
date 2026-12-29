//! In-process dirty invalidation for on-access integration sync and write-back (`CL-1030`).
use checklist_store_core::Identity;
use std::cell::RefCell;
use std::future::Future;
use std::sync::{
    Arc, Mutex, MutexGuard, OnceLock,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
type Entry = (u64, Identity, Arc<AtomicBool>);
static NEXT_ID: AtomicU64 = AtomicU64::new(1);
static REGISTRY: OnceLock<Mutex<Vec<Entry>>> = OnceLock::new();
thread_local! { static SCOPED: RefCell<Option<Arc<AtomicBool>>> = const { RefCell::new(None) }; }
/// RAII guard unregistering an `AtomicBool` dirty flag on drop.
pub struct PendingWorkRegistration(u64);
impl Drop for PendingWorkRegistration {
    fn drop(&mut self) {
        lock_registry().retain(|(id, _, _)| *id != self.0);
    }
}
struct ScopeGuard(Option<Arc<AtomicBool>>);
impl Drop for ScopeGuard {
    fn drop(&mut self) {
        SCOPED.with(|c| *c.borrow_mut() = self.0.take());
    }
}
fn lock_registry() -> MutexGuard<'static, Vec<Entry>> {
    REGISTRY
        .get_or_init(|| Mutex::new(Vec::new()))
        .lock()
        .unwrap_or_else(|p| p.into_inner())
}
/// Register a process-local dirty flag for `identity`; removed automatically on drop.
pub fn register_pending_work_flag(
    identity: Identity,
    flag: Arc<AtomicBool>,
) -> PendingWorkRegistration {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    lock_registry().push((id, identity, flag));
    PendingWorkRegistration(id)
}
/// Mark waiting integration work pending for every trigger registered under `identity`.
pub fn mark_integration_work_pending(identity: Identity) {
    for (_, registered_id, flag) in lock_registry().iter() {
        if *registered_id == identity {
            flag.store(true, Ordering::SeqCst);
        }
    }
}
/// Capture integration/write-back mutations on the current task so callers mark dirty after commit.
pub async fn scope_integration_work_mutations<F: Future>(fut: F) -> (F::Output, bool) {
    let flag = Arc::new(AtomicBool::new(false));
    let mut fut = std::pin::pin!(fut);
    let out = std::future::poll_fn(|cx| {
        let prev = SCOPED.with(|c| c.borrow_mut().replace(Arc::clone(&flag)));
        let _restore = ScopeGuard(prev);
        fut.as_mut().poll(cx)
    })
    .await;
    (out, flag.load(Ordering::Acquire))
}
pub(crate) fn record_integration_work_mutation() {
    let captured = SCOPED.with(|c| {
        c.borrow().as_ref().is_some_and(|f| {
            f.store(true, Ordering::Release);
            true
        })
    });
    if !captured {
        for (_, _, flag) in lock_registry().iter() {
            flag.store(true, Ordering::SeqCst);
        }
    }
}
