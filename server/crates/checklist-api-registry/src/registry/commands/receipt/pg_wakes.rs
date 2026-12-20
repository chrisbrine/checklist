use checklist_store_activity_service::events::{Wake, WakeListener};
use checklist_store_runtime::{Store, cache::CacheCheckpoint};
use sqlx::PgPool;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use tokio::{sync::watch, task::JoinHandle};

pub(super) async fn spawn_wake_forwarder(
    pool: &PgPool,
    cache_store: Arc<Store>,
) -> (JoinHandle<()>, watch::Receiver<()>, Arc<AtomicU64>) {
    let (notify, wakes_rx) = watch::channel(());
    let listener = WakeListener::connect_pool(pool).await.unwrap();
    // Mirror production `application/listen.rs`: prime the cache checkpoint
    // before forwarding wakes and advance the cache on `Wake::Changes`.
    // Use `cache_store` (backed by `pool`, separate from `reader_pool`) so
    // `Registry`'s receipt-read transaction counter stays isolated.
    let checkpoint = cache_store.advance_cache(None).await.ok();
    let cache_advances = Arc::new(AtomicU64::new(0));
    let task = tokio::spawn(forward_wakes(
        cache_store,
        listener,
        checkpoint,
        notify,
        cache_advances.clone(),
    ));
    (task, wakes_rx, cache_advances)
}

async fn forward_wakes(
    store: Arc<Store>,
    mut listener: WakeListener,
    mut checkpoint: Option<CacheCheckpoint>,
    notify: watch::Sender<()>,
    cache_advances: Arc<AtomicU64>,
) {
    while let Ok(wake) = listener.next().await {
        checkpoint = handle_wake(&store, wake, checkpoint, &notify, &cache_advances).await;
    }
}

async fn handle_wake(
    store: &Store,
    wake: Wake,
    checkpoint: Option<CacheCheckpoint>,
    notify: &watch::Sender<()>,
    cache_advances: &AtomicU64,
) -> Option<CacheCheckpoint> {
    match wake {
        Wake::Changes => advance_on_changes(store, checkpoint, notify, cache_advances).await,
        Wake::Jobs => {
            notify.send_replace(());
            checkpoint
        }
        Wake::Reconnected | Wake::BrowserAuthority => checkpoint,
    }
}

async fn advance_on_changes(
    store: &Store,
    checkpoint: Option<CacheCheckpoint>,
    notify: &watch::Sender<()>,
    cache_advances: &AtomicU64,
) -> Option<CacheCheckpoint> {
    let next = store.advance_cache(checkpoint).await.ok();
    if next.is_some() {
        cache_advances.fetch_add(1, Ordering::Relaxed);
    } else {
        store.flush_cache();
    }
    notify.send_replace(());
    next
}

#[cfg(test)]
mod tests {
    use super::*;
    use checklist_store_admission::proof::AdmissionKey;
    use checklist_store_core::Identity;
    use uuid::Uuid;

    #[tokio::test]
    async fn failed_advance_cache_does_not_increment_cache_advances() {
        let pool = PgPool::connect_lazy("postgres://127.0.0.1:1/closed").unwrap();
        pool.close().await;
        let identity = Identity {
            server_id: Uuid::new_v4(),
            incarnation: Uuid::new_v4(),
        };
        let store = Store::for_verified_primary(pool, identity, AdmissionKey::new(&[19; 32]));
        let (notify, mut wakes_rx) = watch::channel(());
        wakes_rx.borrow_and_update();
        let cache_advances = AtomicU64::new(0);

        let next = handle_wake(&store, Wake::Changes, None, &notify, &cache_advances).await;
        assert!(next.is_none());
        assert_eq!(cache_advances.load(Ordering::Relaxed), 0);
        assert!(wakes_rx.has_changed().unwrap());
    }
}
