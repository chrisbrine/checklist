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
        Wake::Changes => {
            let next = store.advance_cache(checkpoint).await.ok();
            cache_advances.fetch_add(1, Ordering::Relaxed);
            if next.is_none() {
                store.flush_cache();
            }
            notify.send_replace(());
            next
        }
        Wake::Jobs => {
            notify.send_replace(());
            checkpoint
        }
        Wake::Reconnected | Wake::BrowserAuthority => checkpoint,
    }
}
